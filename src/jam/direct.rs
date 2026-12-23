//! Direct jams: the room lives on its creator's computer, and guests reach it over QUIC through a
//! hole punched in both NATs, introduced by the jam server; where that fails, through a tunnel the
//! server carries.
//!
//! What travels is the jam's own frames, sealed end to end as always: QUIC (and the tunnel) only
//! carry them. Nothing here checks who is at the other end; the host's relay lets in only hellos
//! for this jam's rooms, and only to join.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jam_proto::frame::{probe, read_frame, write_frame, ErrorKind, RoomId, Token, ToClient, ToServer, MAX_FRAME};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio::time::{sleep, sleep_until, timeout, Instant};

use super::session::Writer;

const ALPN: &[u8] = b"oxytide-jam/1";
const SERVER_NAME: &str = "oxytide-jam";
/// Probes go out this often until the server has seen one, for this long at most.
const PROBE_EVERY: Duration = Duration::from_millis(250);
const PROBE_FOR: Duration = Duration::from_secs(3);
/// How long a guest tries to get through before it asks for the tunnel.
const PUNCH_FOR: Duration = Duration::from_secs(5);
/// The host probes this often, so that its NAT keeps its address for it.
const KEEP_MAPPING: Duration = Duration::from_secs(15);
/// The host's control connection pings this often (the server drops silent ones after 5 s).
const CONTROL_PING: Duration = Duration::from_secs(1);
/// Lost control connections are tried again after this.
const CONTROL_RETRY: Duration = Duration::from_secs(2);
/// Packets a host sends a guest's way to open its own NAT, and how far apart.
const PUNCHES: u32 = 10;
const PUNCH_GAP: Duration = Duration::from_millis(100);
/// How long whoever comes in has to say hello.
const FIRST_FRAME: Duration = Duration::from_secs(5);
const CONNECT: Duration = Duration::from_secs(5);
const QUIC_IDLE: Duration = Duration::from_secs(15);
const QUIC_KEEP_ALIVE: Duration = Duration::from_secs(5);
/// Streams one QUIC connection may have open at once.
const STREAMS_PER_CONNECTION: u32 = 4;
/// QUIC connections a host keeps per way into its room (gone guests' linger until they time out).
const CONNECTIONS_PER_WAY_IN: usize = 2;
/// How long a closing endpoint may take to tell the other side.
const GOODBYE: Duration = Duration::from_millis(500);

/// The rooms a host lets in (the jam's, and a moment after a kick also the new one).
pub type Allowed = Arc<Mutex<Vec<RoomId>>>;

/// How a guest reached its host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    Direct,
    Tunnel,
    Lan,
}

pub enum HostError {
    /// The server does not know about direct jams (1.3.0).
    Unsupported,
    Failed(String),
}

/// What a guest reached: read and write frames here as with a relay.
pub struct Reached {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Writer,
    pub path: Path,
}

/// A guest's QUIC connection to its host, kept for reconnects.
pub struct GuestLink {
    endpoint: quinn::Endpoint,
    conn: quinn::Connection,
}

impl GuestLink {
    /// Closes the connection, so that the host knows at once.
    pub async fn close(self) {
        goodbye(&self.endpoint).await;
    }
}

async fn goodbye(endpoint: &quinn::Endpoint) {
    endpoint.close(0u32.into(), b"");
    let _ = timeout(GOODBYE, endpoint.wait_idle()).await;
}

/// Holds this app's rooms on the server and lets their guests in. Dropping it lets go of all.
pub struct HostLink {
    endpoint: quinn::Endpoint,
    hosting: Arc<Hosting>,
    accept: JoinHandle<()>,
    /// One control connection per room held (a second one for a moment after a kick).
    rooms: Vec<(RoomId, JoinHandle<()>)>,
}

impl Drop for HostLink {
    fn drop(&mut self) {
        self.accept.abort();
        for (_, t) in &self.rooms {
            t.abort();
        }
        self.endpoint.close(0u32.into(), b"");
    }
}

/// Frames read off a stream without losing any when a read is given up (cancel-safe).
struct Frames<R> {
    r: R,
    buf: Vec<u8>,
}

impl<R: AsyncRead + Unpin> Frames<R> {
    fn new(r: R) -> Self {
        Self { r, buf: Vec::new() }
    }

    async fn next(&mut self) -> io::Result<Vec<u8>> {
        loop {
            if let Some(len) = self.buf.first_chunk::<4>().map(|b| u32::from_be_bytes(*b) as usize) {
                if len == 0 || len > MAX_FRAME {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "bad frame length"));
                }
                if self.buf.len() >= 4 + len {
                    let body = self.buf[4..4 + len].to_vec();
                    self.buf.drain(..4 + len);
                    return Ok(body);
                }
            }
            if self.r.read_buf(&mut self.buf).await? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }

    /// The stream, with what was read ahead put back in front.
    fn into_reader(self) -> impl AsyncRead + Send + Unpin
    where
        R: Send,
    {
        io::Cursor::new(self.buf).chain(self.r)
    }
}

// ------------------------------------------------------------------- QUIC

fn provider() -> Arc<CryptoProvider> {
    // ring, as for HTTPS (no aws-lc: it does not cross-build for every target); post-quantum key
    // exchange adds nothing here, where the content is sealed end to end anyway
    #[allow(deprecated, reason = "ring has no post-quantum key exchange; see above")]
    Arc::new(rustls::crypto::ring::default_provider())
}

fn transport() -> Arc<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    // (15 s fit in QUIC's idle timeout type: this cannot fail)
    t.max_idle_timeout(quinn::IdleTimeout::try_from(QUIC_IDLE).ok());
    t.keep_alive_interval(Some(QUIC_KEEP_ALIVE));
    // a guest needs one stream at a time (a new one after a reconnect, while the old one closes)
    t.max_concurrent_bidi_streams(STREAMS_PER_CONNECTION.into());
    t.max_concurrent_uni_streams(0u32.into());
    Arc::new(t)
}

fn server_config() -> Result<quinn::ServerConfig, String> {
    let fail = |e: &dyn std::fmt::Display| format!("Could not open a direct jam ({e})");
    let made = rcgen::generate_simple_self_signed(vec![SERVER_NAME.to_string()]).map_err(|e| fail(&e))?;
    let key = PrivatePkcs8KeyDer::from(made.signing_key.serialize_der());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| fail(&e))?
        .with_no_client_auth()
        .with_single_cert(vec![made.cert.der().clone()], key.into())
        .map_err(|e| fail(&e))?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let crypto = QuicServerConfig::try_from(tls).map_err(|e| fail(&e))?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(transport());
    Ok(config)
}

fn client_config() -> Result<quinn::ClientConfig, String> {
    let fail = |e: &dyn std::fmt::Display| format!("Could not reach the jam directly ({e})");
    let mut tls = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| fail(&e))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCert(provider())))
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let crypto = QuicClientConfig::try_from(tls).map_err(|e| fail(&e))?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(transport());
    Ok(config)
}

/// Takes any certificate: everything said in a jam is sealed end to end with the room's key
/// already, so QUIC adds no secrecy that matters, and whoever sits in the path can only disturb
/// the connection, as with the relay's plain TCP. (The handshake's signature is still checked.)
#[derive(Debug)]
struct AnyCert(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyCert {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// A UDP socket for QUIC, and a second handle on it for probes and punches (sent only, never read:
/// QUIC reads everything that comes, and drops what is not QUIC).
fn udp() -> io::Result<(std::net::UdpSocket, std::net::UdpSocket)> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_nonblocking(true)?;
    let raw = socket.try_clone()?;
    Ok((socket, raw))
}

fn endpoint(socket: std::net::UdpSocket, server: Option<quinn::ServerConfig>) -> io::Result<quinn::Endpoint> {
    quinn::Endpoint::new(quinn::EndpointConfig::default(), server, socket, Arc::new(quinn::TokioRuntime))
}

// ------------------------------------------------------------------- host

/// What the host's tasks share.
struct Hosting {
    server: SocketAddr,
    relay_port: u16,
    allowed: Allowed,
    /// Ways in at once (QUIC streams and tunnels): the room holds no more.
    gate: Arc<Semaphore>,
    /// QUIC connections at once, whoever knows this app's address tries.
    max_connections: usize,
    raw: std::net::UdpSocket,
}

impl HostLink {
    /// Holds `room` on the server at `server` and lets guests in to the relay on `relay_port`.
    pub async fn open(server: &(String, u16), room: RoomId, relay_port: u16, allowed: Allowed, max_in: usize) -> Result<Self, HostError> {
        let failed = |e: &dyn std::fmt::Display| HostError::Failed(format!("Could not reach the jam server ({e})"));
        let stream = match timeout(CONNECT, TcpStream::connect((server.0.as_str(), server.1))).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(failed(&e)),
            Err(_) => return Err(failed(&"no answer")),
        };
        let addr = stream.peer_addr().map_err(|e| failed(&e))?;
        let (stream, token, claim) = register(stream, room, [0; 16]).await?;
        let (socket, raw) = udp().map_err(|e| failed(&e))?;
        let endpoint = endpoint(socket, Some(server_config().map_err(HostError::Failed)?)).map_err(|e| failed(&e))?;
        let hosting = Arc::new(Hosting { server: addr, relay_port, allowed, gate: Arc::new(Semaphore::new(max_in)), max_connections: max_in.saturating_mul(CONNECTIONS_PER_WAY_IN), raw });
        let control = tokio::spawn(control(hosting.clone(), room, stream, token, claim));
        let accept = tokio::spawn(accept_quic(endpoint.clone(), hosting.clone()));
        Ok(Self { endpoint, hosting, accept, rooms: vec![(room, control)] })
    }

    /// Holds another room as well (the new one after a kick), on the same connection for guests.
    ///
    /// # Errors
    /// As `open`.
    pub async fn hold(&mut self, room: RoomId) -> Result<(), HostError> {
        let failed = |e: &dyn std::fmt::Display| HostError::Failed(format!("Could not reach the jam server ({e})"));
        let stream = match timeout(CONNECT, TcpStream::connect(self.hosting.server)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(failed(&e)),
            Err(_) => return Err(failed(&"no answer")),
        };
        let (stream, token, claim) = register(stream, room, [0; 16]).await?;
        self.rooms.push((room, tokio::spawn(control(self.hosting.clone(), room, stream, token, claim))));
        Ok(())
    }

    /// Lets go of every room, and closes the guests' connections, so that they know at once.
    pub async fn close(self) {
        self.accept.abort();
        for (_, t) in &self.rooms {
            t.abort();
        }
        goodbye(&self.endpoint).await;
    }

    /// Lets go of `room` on the server.
    pub fn release(&mut self, room: RoomId) {
        self.rooms.retain(|(r, t)| {
            if *r == room {
                t.abort();
            }
            *r != room
        });
    }
}

/// Asks the server to hold `room` for this app; the connection, the probe token and the claim.
async fn register(mut stream: TcpStream, room: RoomId, claim: Token) -> Result<(TcpStream, Token, Token), HostError> {
    let _ = stream.set_nodelay(true);
    let failed = |e: &dyn std::fmt::Display| HostError::Failed(format!("Could not reach the jam server ({e})"));
    write_frame(&mut stream, &ToServer::Host { room, claim }.encode()).await.map_err(|e| failed(&e))?;
    // a server that does not know `Host` closes the connection
    let answer = match timeout(CONNECT, read_frame(&mut stream)).await {
        Ok(Ok(body)) => ToClient::decode(&body),
        Ok(Err(_)) => return Err(HostError::Unsupported),
        Err(_) => return Err(failed(&"no answer")),
    };
    match answer {
        Some(ToClient::Hosting { token, claim }) => Ok((stream, token, claim)),
        Some(ToClient::Error(ErrorKind::HostTaken)) => Err(HostError::Failed("Someone else already hosts this jam".into())),
        Some(ToClient::Error(ErrorKind::ServerFull)) => Err(HostError::Failed("The jam server is full right now".into())),
        _ => Err(HostError::Unsupported),
    }
}

/// Keeps the room held: pings, probes, punches toward guests and takes tunnels; takes the room
/// back (with its claim) when the connection drops.
async fn control(h: Arc<Hosting>, room: RoomId, mut stream: TcpStream, mut token: Token, claim: Token) {
    loop {
        serve_control(&h, stream, token).await;
        loop {
            sleep(CONTROL_RETRY).await;
            let Ok(Ok(s)) = timeout(CONNECT, TcpStream::connect(h.server)).await else { continue };
            match register(s, room, claim).await {
                Ok((s, t, _)) => {
                    stream = s;
                    token = t;
                    break;
                }
                Err(HostError::Failed(e)) => log::info!("jam: could not hold the room again ({e})"),
                Err(HostError::Unsupported) => {}
            }
        }
    }
}

async fn serve_control(h: &Arc<Hosting>, stream: TcpStream, token: Token) {
    let (r, mut w) = stream.into_split();
    let mut frames = Frames::new(r);
    let mut ping = tokio::time::interval(CONTROL_PING);
    let mut next_probe = Instant::now();
    let mut seen = false;
    loop {
        tokio::select! {
            body = frames.next() => {
                let Ok(body) = body else { return };
                match ToClient::decode(&body) {
                    Some(ToClient::Seen { .. }) => seen = true,
                    Some(ToClient::Incoming { addr }) => {
                        if let Ok(raw) = h.raw.try_clone() {
                            tokio::spawn(punch(raw, addr));
                        }
                    }
                    Some(ToClient::Dial { id }) => {
                        tokio::spawn(tunnel_in(h.clone(), id));
                    }
                    _ => {}
                }
            }
            _ = ping.tick() => {
                if write_frame(&mut w, &ToServer::Ping { client_time: 0 }.encode()).await.is_err() {
                    return;
                }
            }
            () = sleep_until(next_probe) => {
                let _ = h.raw.send_to(&probe(&token), h.server);
                next_probe = Instant::now() + if seen { KEEP_MAPPING } else { PROBE_EVERY };
            }
        }
    }
}

/// A few packets toward a guest, so that this side's NAT lets its packets in.
async fn punch(raw: std::net::UdpSocket, to: SocketAddrV4) {
    for _ in 0..PUNCHES {
        // (one byte: not QUIC, so dropped by the guest's endpoint)
        let _ = raw.send_to(&[0], to);
        sleep(PUNCH_GAP).await;
    }
}

/// Takes a tunnel the server announced, and lets it in.
async fn tunnel_in(h: Arc<Hosting>, id: u64) {
    let Ok(Ok(mut s)) = timeout(CONNECT, TcpStream::connect(h.server)).await else { return };
    let _ = s.set_nodelay(true);
    if write_frame(&mut s, &ToServer::Accept { id }.encode()).await.is_err() {
        return;
    }
    let (r, w) = s.into_split();
    let_in(&h, r, w).await;
}

async fn accept_quic(endpoint: quinn::Endpoint, h: Arc<Hosting>) {
    while let Some(incoming) = endpoint.accept().await {
        if endpoint.open_connections() >= h.max_connections {
            incoming.refuse();
            continue;
        }
        let h = h.clone();
        tokio::spawn(async move {
            let Ok(conn) = incoming.await else { return };
            while let Ok((send, recv)) = conn.accept_bi().await {
                let h = h.clone();
                tokio::spawn(async move { let_in(&h, recv, send).await });
            }
        });
    }
}

/// One way in (a QUIC stream or a tunnel): its hello must be for one of this jam's rooms, and not
/// to open one; then it is joined to the relay.
async fn let_in<R, W>(h: &Hosting, r: R, w: W)
where
    R: AsyncRead + Send + Unpin,
    W: AsyncWrite + Send + Unpin,
{
    let Ok(_permit) = h.gate.clone().try_acquire_owned() else { return };
    let mut frames = Frames::new(r);
    let Ok(Ok(body)) = timeout(FIRST_FRAME, frames.next()).await else { return };
    let Some(ToServer::Hello { room, create: false, .. }) = ToServer::decode(&body) else { return };
    if !h.allowed.lock().unwrap_or_else(PoisonError::into_inner).contains(&room) {
        return;
    }
    let Ok(mut relay) = TcpStream::connect((Ipv4Addr::LOCALHOST, h.relay_port)).await else { return };
    let _ = relay.set_nodelay(true);
    if write_frame(&mut relay, &body).await.is_err() {
        return;
    }
    let mut outside = tokio::io::join(frames.into_reader(), w);
    let _ = tokio::io::copy_bidirectional(&mut outside, &mut relay).await;
}

// ------------------------------------------------------------------ guest

/// Reaches the host of a direct jam, after the server said `Hosted` on `server`: over the kept
/// QUIC connection, on the local network, through a punched hole, or else the server's tunnel
/// (`punch == false` goes straight there).
///
/// # Errors
/// Only when nothing worked, not even the tunnel (English text for the window).
pub async fn reach(server: (OwnedReadHalf, OwnedWriteHalf), token: Token, room: RoomId, link: &mut Option<GuestLink>, punch: bool, lan: bool) -> Result<Reached, String> {
    if let Some(l) = link.as_ref().filter(|l| l.conn.close_reason().is_none()) {
        if let Ok((send, recv)) = l.conn.open_bi().await {
            return Ok(Reached { reader: Box::new(recv), writer: Box::new(send), path: Path::Direct });
        }
    }
    *link = None;
    let (r, mut w) = server;
    let server_addr = r.peer_addr().map_err(|e| format!("Could not reach the jam ({e})"))?;
    let mut frames = Frames::new(r);
    let got = {
        let look = async {
            if lan {
                super::lan::find(room).await
            } else {
                None
            }
        };
        // (IPv4 only: a server reached over IPv6 cannot tell an IPv4 address)
        let through = async {
            if punch && server_addr.is_ipv4() {
                punch_through(&mut frames, server_addr, token).await
            } else {
                None
            }
        };
        tokio::pin!(look, through);
        let mut looked = !lan;
        loop {
            tokio::select! {
                found = &mut look, if !looked => match found {
                    Some(a) => break Got::Lan(a),
                    None => looked = true,
                },
                direct = &mut through => break Got::Direct(direct),
            }
        }
    };
    match got {
        Got::Lan(a) => {
            let s = timeout(CONNECT, TcpStream::connect(a)).await.map_err(|_| "Could not reach the jam".to_string())?.map_err(|e| format!("Could not reach the jam ({e})"))?;
            let _ = s.set_nodelay(true);
            let (r, w) = s.into_split();
            Ok(Reached { reader: Box::new(r), writer: Box::new(w), path: Path::Lan })
        }
        Got::Direct(Some((l, send, recv))) => {
            *link = Some(l);
            Ok(Reached { reader: Box::new(recv), writer: Box::new(send), path: Path::Direct })
        }
        Got::Direct(None) => {
            write_frame(&mut w, &ToServer::Tunnel.encode()).await.map_err(|e| format!("Could not reach the jam ({e})"))?;
            Ok(Reached { reader: Box::new(frames.into_reader()), writer: Box::new(w), path: Path::Tunnel })
        }
    }
}

enum Got {
    Lan(SocketAddr),
    Direct(Option<(GuestLink, quinn::SendStream, quinn::RecvStream)>),
}

/// Probes until the server says where the host is, then connects to it over QUIC.
async fn punch_through(frames: &mut Frames<OwnedReadHalf>, server: SocketAddr, token: Token) -> Option<(GuestLink, quinn::SendStream, quinn::RecvStream)> {
    let (socket, raw) = udp().ok()?;
    let mut endpoint = endpoint(socket, None).ok()?;
    endpoint.set_default_client_config(client_config().ok()?);
    let give_up = Instant::now() + PROBE_FOR;
    let mut next = Instant::now();
    let host = loop {
        tokio::select! {
            body = frames.next() => {
                if let Some(ToClient::Peer { addr }) = ToClient::decode(&body.ok()?) {
                    break addr;
                }
            }
            () = sleep_until(next) => {
                let _ = raw.send_to(&probe(&token), server);
                next = Instant::now() + PROBE_EVERY;
            }
            () = sleep_until(give_up) => return None,
        }
    };
    let connecting = endpoint.connect(SocketAddr::V4(host), SERVER_NAME).ok()?;
    let conn = timeout(PUNCH_FOR, connecting).await.ok()?.ok()?;
    let (send, recv) = conn.open_bi().await.ok()?;
    Some((GuestLink { endpoint, conn }, send, recv))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jam_proto::frame::{read_frame, write_frame, ToClient, ToServer, PROTO_VERSION};
    use jam_proto::relay::{Limits, Relay};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream, UdpSocket};

    const ROOM: RoomId = [42; 16];

    /// A jam server on loopback, TCP and UDP on one port.
    async fn server() -> (String, u16) {
        loop {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let Ok(udp) = UdpSocket::bind(addr).await else { continue };
            let relay = Relay::new(Limits::default());
            let r = relay.clone();
            tokio::spawn(async move { r.serve(listener).await });
            tokio::spawn(async move { relay.serve_udp(udp).await });
            return ("127.0.0.1".into(), addr.port());
        }
    }

    /// The creator's own relay with `ROOM` opened in it; the opener is kept alive.
    async fn local_room() -> (u16, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let relay = Relay::new(Limits::default());
        tokio::spawn(async move { relay.serve(listener).await });
        let mut opener = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        write_frame(&mut opener, &ToServer::Hello { version: PROTO_VERSION, room: ROOM, create: true }.encode()).await.unwrap();
        assert!(matches!(ToClient::decode(&read_frame(&mut opener).await.unwrap()), Some(ToClient::Welcome { .. })));
        (port, opener)
    }

    async fn host(server: &(String, u16), max_in: usize) -> (HostLink, TcpStream) {
        let (port, opener) = local_room().await;
        let allowed: Allowed = Arc::new(Mutex::new(vec![ROOM]));
        let link = match HostLink::open(server, ROOM, port, allowed, max_in).await {
            Ok(l) => l,
            Err(HostError::Unsupported) => panic!("unsupported"),
            Err(HostError::Failed(e)) => panic!("{e}"),
        };
        (link, opener)
    }

    /// A guest asking the server for `ROOM` and reaching its host.
    async fn guest(server: &(String, u16), punch: bool, link: &mut Option<GuestLink>) -> Reached {
        let mut s = TcpStream::connect((server.0.as_str(), server.1)).await.unwrap();
        write_frame(&mut s, &ToServer::Hello { version: PROTO_VERSION, room: ROOM, create: false }.encode()).await.unwrap();
        let Some(ToClient::Hosted { token }) = ToClient::decode(&read_frame(&mut s).await.unwrap()) else { panic!("not hosted") };
        reach(s.into_split(), token, ROOM, link, punch, false).await.unwrap()
    }

    /// Says hello over what was reached; the first answer that is not about the introduction.
    async fn hello(reached: &mut Reached, room: RoomId, create: bool) -> Option<ToClient> {
        write_frame(&mut reached.writer, &ToServer::Hello { version: PROTO_VERSION, room, create }.encode()).await.ok()?;
        loop {
            let body = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut reached.reader)).await.expect("an answer in time").ok()?;
            match ToClient::decode(&body)? {
                ToClient::Seen { .. } | ToClient::Peer { .. } => {}
                other => return Some(other),
            }
        }
    }

    /// A QUIC connection straight to the host's endpoint, as anyone who knows its address can try.
    async fn knock(link: &HostLink) -> Option<quinn::Connection> {
        let port = link.endpoint.local_addr().unwrap().port();
        let (socket, _raw) = udp().unwrap();
        let mut endpoint = endpoint(socket, None).unwrap();
        endpoint.set_default_client_config(client_config().unwrap());
        let connecting = endpoint.connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), SERVER_NAME).ok()?;
        let conn = tokio::time::timeout(Duration::from_secs(3), connecting).await.ok()?.ok()?;
        // (a refused one may still finish its handshake: it is closed right after)
        tokio::time::sleep(Duration::from_millis(200)).await;
        conn.close_reason().is_none().then_some(conn)
    }

    #[tokio::test]
    async fn the_host_takes_no_more_connections_than_its_room_could_use() {
        let server = server().await;
        let (link, _opener) = host(&server, 1).await;
        let mut kept = Vec::new();
        for _ in 0..2 {
            kept.push(knock(&link).await.expect("room for this one"));
        }
        assert!(knock(&link).await.is_none(), "one connection too many was taken");
    }

    #[tokio::test]
    async fn a_guest_reaches_the_host_over_quic() {
        let server = server().await;
        let (_link, _opener) = host(&server, 16).await;
        let mut cache = None;
        let mut reached = guest(&server, true, &mut cache).await;
        assert_eq!(reached.path, Path::Direct);
        assert!(matches!(hello(&mut reached, ROOM, false).await, Some(ToClient::Welcome { .. })));
        assert!(cache.is_some(), "the connection is kept for the next time");
        // the next time goes over the same connection, without asking around again
        let mut again = guest(&server, true, &mut cache).await;
        assert_eq!(again.path, Path::Direct);
        assert!(matches!(hello(&mut again, ROOM, false).await, Some(ToClient::Welcome { .. })));
    }

    #[tokio::test]
    async fn a_failed_punch_goes_through_the_tunnel() {
        let server = server().await;
        let (_link, _opener) = host(&server, 16).await;
        let mut reached = guest(&server, false, &mut None).await;
        assert_eq!(reached.path, Path::Tunnel);
        assert!(matches!(hello(&mut reached, ROOM, false).await, Some(ToClient::Welcome { .. })));
    }

    #[tokio::test]
    async fn the_host_lets_in_only_its_own_room() {
        let server = server().await;
        let (_link, _opener) = host(&server, 16).await;
        let mut other = guest(&server, true, &mut None).await;
        assert_eq!(hello(&mut other, [7; 16], false).await, None, "another room");
        let mut create = guest(&server, false, &mut None).await;
        assert_eq!(hello(&mut create, ROOM, true).await, None, "opening one");
    }

    #[tokio::test]
    async fn the_host_takes_no_more_than_its_room_holds() {
        let server = server().await;
        let (_link, _opener) = host(&server, 1).await;
        let mut first = guest(&server, true, &mut None).await;
        assert!(matches!(hello(&mut first, ROOM, false).await, Some(ToClient::Welcome { .. })));
        let mut second = guest(&server, true, &mut None).await;
        assert_eq!(hello(&mut second, ROOM, false).await, None);
    }

    #[tokio::test]
    async fn a_link_ends_with_its_host() {
        let server = server().await;
        let (link, _opener) = host(&server, 16).await;
        let mut reached = guest(&server, true, &mut None).await;
        assert!(matches!(hello(&mut reached, ROOM, false).await, Some(ToClient::Welcome { .. })));
        drop(link);
        let mut rest = Vec::new();
        let ended = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match reached.reader.read_buf(&mut rest).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => rest.clear(),
                }
            }
        })
        .await;
        assert!(ended.is_ok(), "the guest notices");
        let _ = reached.writer.shutdown().await;
    }
}

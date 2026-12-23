//! The relay: rooms by id, members by number, and one order for everything said in a room.
//!
//! It forwards sealed data and knows nothing about what is in it. Everything it holds is bounded
//! (see [`Limits`]); a client that does not keep up or talks too much is cut off.
//!
//! A room can also live on its creator's computer (a direct jam): then the relay only introduces
//! guests to that host (UDP probes tell it everyone's public address), and carries the bytes of a
//! guest who cannot get through (a tunnel).

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::time::timeout;

use crate::frame::{read_frame, read_probe, write_frame, ErrorKind, RoomId, Token, ToClient, ToServer, PROTO_VERSION};

/// How long a new connection has to say hello, and how long anyone may stay silent.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const IDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// Messages waiting for one client; a client this far behind is dropped.
const OUTBOX: usize = 256;
/// How long a closed connection is still read from (see `connection`).
const LINGER: Duration = Duration::from_secs(1);
/// A guest waiting to be introduced stays this long at most, and may be silent this long.
const INTRO_LIFETIME: Duration = Duration::from_secs(60);
const INTRO_IDLE: Duration = Duration::from_secs(15);
/// How long a host has to take a tunnel it was told about.
const DIAL_WAIT: Duration = Duration::from_secs(5);
/// A tunnel that carried nothing either way this long is closed.
const TUNNEL_IDLE: Duration = Duration::from_secs(30);
/// Introductions and tunnels being set up, per room the relay can hold.
const PENDING_PER_ROOM: usize = 4;
/// Messages waiting for a host or a guest being introduced.
const TELL: usize = 64;
const NO_CLAIM: Token = [0; 16];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_rooms: usize,
    pub max_members: usize,
    pub max_per_ip: usize,
    pub frames_per_sec: u32,
    pub bytes_per_sec: u32,
    /// UDP probes from one address per second; more are ignored.
    pub max_probes_per_ip: u32,
    /// Addresses whose probes are counted each second (a sender can claim any address over UDP);
    /// probes from more are ignored until the next second.
    pub max_probers: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { max_rooms: 256, max_members: 16, max_per_ip: 8, frames_per_sec: 50, bytes_per_sec: 2 << 20, max_probes_per_ip: 20, max_probers: 4096 }
    }
}

type Outbox = mpsc::Sender<Arc<Vec<u8>>>;

struct Member {
    outbox: Outbox,
    /// Tells the member's reader to stop when the relay drops it.
    gone: Arc<Notify>,
}

struct Room {
    next_member: u32,
    seq: u64,
    members: HashMap<u32, Member>,
}

/// A room that lives on its creator's computer.
struct Host {
    /// To the host's control connection.
    tell: mpsc::Sender<ToClient>,
    gone: Arc<Notify>,
    claim: Token,
    token: Token,
    addr: Option<SocketAddrV4>,
    tunnels: usize,
    /// Which control connection this is (one may replace another).
    serial: u64,
}

/// A guest of a hosted room, waiting to learn where its host is.
struct Intro {
    room: RoomId,
    tell: mpsc::Sender<ToClient>,
    addr: Option<SocketAddrV4>,
    introduced: bool,
}

type Halves = (OwnedReadHalf, OwnedWriteHalf);

/// A tunnel the host was told about and has not taken yet.
struct Dial {
    take: oneshot::Sender<Halves>,
}

#[derive(Default)]
struct State {
    rooms: HashMap<RoomId, Room>,
    per_ip: HashMap<IpAddr, usize>,
    connections: usize,
    hosts: HashMap<RoomId, Host>,
    host_tokens: HashMap<Token, RoomId>,
    intros: HashMap<Token, Intro>,
    dials: HashMap<u64, Dial>,
    /// Probes per address in the current second.
    probes: HashMap<IpAddr, u32>,
    probe_window: Option<Instant>,
    serial: u64,
}

fn random<const N: usize>() -> Option<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).ok()?;
    Some(b)
}

/// An IPv4 address as such, also when it came mapped into IPv6.
fn v4(addr: SocketAddr) -> Option<SocketAddrV4> {
    match addr {
        SocketAddr::V4(a) => Some(a),
        SocketAddr::V6(a) => a.ip().to_ipv4_mapped().map(|ip| SocketAddrV4::new(ip, a.port())),
    }
}

/// Cheap to clone: all clones are the same relay.
#[derive(Clone)]
pub struct Relay {
    state: Arc<Mutex<State>>,
    limits: Limits,
    base: Instant,
}

impl Relay {
    #[must_use]
    pub fn new(limits: Limits) -> Self {
        Self { state: Arc::default(), limits, base: Instant::now() }
    }

    /// Takes connections for as long as it runs; failed accepts (out of file descriptors and the
    /// like) are retried.
    pub async fn serve(&self, listener: TcpListener) {
        loop {
            let (stream, peer) = match listener.accept().await {
                Ok(c) => c,
                // out of file descriptors and the like: wait a little instead of spinning
                Err(e) => {
                    log::warn!("accepting a connection failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let relay = self.clone();
            tokio::spawn(async move { relay.connection(stream, peer).await });
        }
    }

    /// Rooms and connections right now.
    #[must_use]
    pub fn stats(&self) -> (usize, usize) {
        let s = self.lock();
        (s.rooms.len() + s.hosts.len(), s.connections)
    }

    /// Reads probes for as long as it runs. It never answers one: what a probe's sender needs to
    /// know (its address) goes out over its TCP connection.
    pub async fn serve_udp(&self, socket: UdpSocket) {
        let mut buf = [0u8; 64];
        loop {
            let (n, from) = match socket.recv_from(&mut buf).await {
                Ok(got) => got,
                // (Windows reports an earlier send's ICMP error here; nothing was sent, but wait)
                Err(e) => {
                    log::debug!("reading a probe failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let (Some(token), Some(addr)) = (read_probe(&buf[..n]), v4(from)) else { continue };
            self.probed(token, addr);
        }
    }

    fn probed(&self, token: Token, addr: SocketAddrV4) {
        let mut s = self.lock();
        let now = Instant::now();
        if s.probe_window.is_none_or(|w| now.duration_since(w) >= Duration::from_secs(1)) {
            s.probe_window = Some(now);
            s.probes.clear();
        }
        // (cleared every second, and at most `max_probers` long until then)
        let ip = IpAddr::V4(*addr.ip());
        if s.probes.len() >= self.limits.max_probers && !s.probes.contains_key(&ip) {
            return;
        }
        let count = s.probes.entry(ip).or_insert(0);
        if *count >= self.limits.max_probes_per_ip {
            return;
        }
        *count += 1;
        let State { hosts, host_tokens, intros, .. } = &mut *s;
        if let Some(room) = host_tokens.get(&token) {
            let Some(host) = hosts.get_mut(room) else { return };
            host.addr = Some(addr);
            let _ = host.tell.try_send(ToClient::Seen { addr });
            for intro in intros.values_mut().filter(|i| i.room == *room) {
                introduce(host, intro);
            }
        } else if let Some(intro) = intros.get_mut(&token) {
            intro.addr = Some(addr);
            let _ = intro.tell.try_send(ToClient::Seen { addr });
            if let Some(host) = hosts.get(&intro.room) {
                introduce(host, intro);
            }
        }
    }

    /// The room clock in µs: monotonic, from when the relay was made.
    #[must_use]
    pub fn now_us(&self) -> u64 {
        u64::try_from(self.base.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // nothing panics while holding it; if it did, the state is still consistent enough to go on
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn connection(self, stream: TcpStream, peer: SocketAddr) {
        let ip = peer.ip();
        let admitted = {
            let mut s = self.lock();
            let n = s.per_ip.entry(ip).or_insert(0);
            if *n >= self.limits.max_per_ip {
                false
            } else {
                *n += 1;
                s.connections += 1;
                true
            }
        };
        let (mut reader, mut writer) = stream.into_split();
        if !admitted {
            log::debug!("refused {ip}: too many connections from it");
            let _ = write_frame(&mut writer, &ToClient::Error(ErrorKind::ServerFull).encode()).await;
            return;
        }
        let _ = writer.as_ref().set_nodelay(true);
        log::debug!("connection from {ip}");
        let first = timeout(HELLO_TIMEOUT, read_frame(&mut reader)).await.ok().and_then(Result::ok).and_then(|b| ToServer::decode(&b));
        match first {
            Some(ToServer::Hello { room, create, .. }) if self.lock().hosts.contains_key(&room) => {
                if create {
                    let _ = write_frame(&mut writer, &ToClient::Error(ErrorKind::RoomExists).encode()).await;
                } else {
                    self.guest(reader, writer, room).await;
                    return self.end(ip, true);
                }
            }
            Some(ToServer::Hello { version, room, create }) => {
                if let Some((room, member)) = self.join(version, room, create, writer).await {
                    self.listen(&mut reader, room, member).await;
                    self.leave(room, member);
                    log::debug!("member {member} from {ip} left");
                }
            }
            Some(ToServer::Host { room, claim }) => {
                self.host(reader, writer, room, claim).await;
                return self.end(ip, true);
            }
            Some(ToServer::Accept { id }) => {
                let take = self.lock().dials.remove(&id);
                if let Some(dial) = take {
                    // a tunnel's host end: it comes from the host's address, which must not run
                    // out of connections because of its guests (`Host::tunnels` bounds them); the
                    // guest's side ends it (see `tunnel`)
                    self.end(ip, false);
                    let _ = dial.take.send((reader, writer));
                    return;
                }
            }
            _ => {}
        }
        // Closing a socket with unread data resets it, and the reset throws away what the peer
        // has not read yet (such as why it was cut off). Read on for a moment first.
        let _ = timeout(LINGER, async {
            let mut sink = [0u8; 4096];
            while matches!(reader.read(&mut sink).await, Ok(n) if n > 0) {}
        })
        .await;
        self.end(ip, true);
    }

    /// A connection from `ip` no longer counts against its address and (`over`) is over.
    fn end(&self, ip: IpAddr, over: bool) {
        let mut s = self.lock();
        if over {
            s.connections = s.connections.saturating_sub(1);
        }
        if let Some(n) = s.per_ip.get_mut(&ip) {
            *n -= 1;
            if *n == 0 {
                s.per_ip.remove(&ip);
            }
        }
    }

    /// Puts the connection in its room; `None` if that did not work out.
    async fn join(&self, version: u16, room: RoomId, create: bool, mut writer: OwnedWriteHalf) -> Option<(RoomId, u32)> {
        let refuse = |kind| ToClient::Error(kind).encode();
        let refusal = match version.cmp(&PROTO_VERSION) {
            std::cmp::Ordering::Less => Some(refuse(ErrorKind::TooOld)),
            std::cmp::Ordering::Greater => Some(refuse(ErrorKind::TooNew)),
            std::cmp::Ordering::Equal => None,
        };
        if let Some(r) = refusal {
            let _ = write_frame(&mut writer, &r).await;
            return None;
        }
        let (outbox, inbox) = mpsc::channel(OUTBOX);
        let gone = Arc::new(Notify::new());
        let admitted = {
            let mut s = self.lock();
            let rooms = s.rooms.len();
            match (s.rooms.get_mut(&room), create) {
                (Some(_), true) => Err(ErrorKind::RoomExists),
                (None, false) => Err(ErrorKind::NoSuchRoom),
                (None, true) if rooms >= self.limits.max_rooms => Err(ErrorKind::ServerFull),
                (Some(r), false) if r.members.len() >= self.limits.max_members => Err(ErrorKind::RoomFull),
                (existing, _) => {
                    let r = match existing {
                        Some(r) => r,
                        None => s.rooms.entry(room).or_insert_with(|| Room { next_member: 1, seq: 0, members: HashMap::new() }),
                    };
                    let member = r.next_member;
                    r.next_member += 1;
                    let mut members: Vec<u32> = r.members.keys().copied().chain([member]).collect();
                    members.sort_unstable();
                    let welcome = ToClient::Welcome { member, server_time: self.now_us(), seq: r.seq, members };
                    // the outbox is new and empty: both fit
                    let _ = outbox.try_send(Arc::new(welcome.encode()));
                    r.members.insert(member, Member { outbox, gone: gone.clone() });
                    Ok(member)
                }
            }
        };
        let member = match admitted {
            Ok(member) => member,
            Err(kind) => {
                let _ = write_frame(&mut writer, &refuse(kind)).await;
                return None;
            }
        };
        tokio::spawn(write_out(writer, inbox, gone));
        {
            let mut s = self.lock();
            if let Some(r) = s.rooms.get_mut(&room) {
                r.seq += 1;
                let joined = ToClient::Joined { seq: r.seq, member };
                broadcast(r, &joined);
            }
        }
        Some((room, member))
    }

    /// Reads what the member says until it leaves, goes silent, talks too much or is dropped.
    async fn listen(&self, reader: &mut OwnedReadHalf, room: RoomId, member: u32) {
        let Some(gone) = self.lock().rooms.get(&room).and_then(|r| r.members.get(&member)).map(|m| m.gone.clone()) else { return };
        let mut window = Instant::now();
        let (mut frames, mut bytes) = (0u32, 0usize);
        loop {
            let body = tokio::select! {
                read = timeout(IDLE_TIMEOUT, read_frame(reader)) => match read {
                    Ok(Ok(body)) => body,
                    _ => return,
                },
                () = gone.notified() => return,
            };
            if window.elapsed() >= Duration::from_secs(1) {
                window = Instant::now();
                frames = 0;
                bytes = 0;
            }
            frames += 1;
            bytes += body.len();
            if frames > self.limits.frames_per_sec || bytes > self.limits.bytes_per_sec as usize {
                self.say(room, member, &ToClient::Error(ErrorKind::RateLimited));
                return;
            }
            match ToServer::decode(&body) {
                Some(ToServer::Send(data)) => {
                    let mut s = self.lock();
                    if let Some(r) = s.rooms.get_mut(&room) {
                        r.seq += 1;
                        broadcast(r, &ToClient::Deliver { seq: r.seq, from: member, data });
                    }
                }
                Some(ToServer::Ping { client_time }) => self.say(room, member, &ToClient::Pong { client_time, server_time: self.now_us() }),
                // a second hello or garbage: not a client of ours
                Some(ToServer::Hello { .. } | ToServer::Host { .. } | ToServer::Tunnel | ToServer::Accept { .. }) | None => return,
            }
        }
    }

    /// A host's control connection: holds its room for as long as it lasts.
    async fn host(&self, reader: OwnedReadHalf, mut writer: OwnedWriteHalf, room: RoomId, claim: Token) {
        let (Some(token), Some(fresh)) = (random::<16>(), random::<16>()) else { return };
        let (tell, mut told) = mpsc::channel(TELL);
        let gone = Arc::new(Notify::new());
        let admitted = {
            let mut s = self.lock();
            let rooms_now = s.rooms.len() + s.hosts.len();
            s.serial += 1;
            let serial = s.serial;
            let held = s.hosts.get(&room).map(|h| (h.claim, h.token, h.tunnels));
            match held {
                Some((held, _, _)) if claim == NO_CLAIM || claim != held => Err(ErrorKind::HostTaken),
                None if rooms_now >= self.limits.max_rooms => Err(ErrorKind::ServerFull),
                held => {
                    // the one that held it lets go (its connection dropped, unseen by the relay)
                    if let Some((_, old_token, _)) = held {
                        s.host_tokens.remove(&old_token);
                        if let Some(old) = s.hosts.get(&room) {
                            old.gone.notify_one();
                        }
                    }
                    let claim = if claim == NO_CLAIM { fresh } else { claim };
                    let tunnels = held.map_or(0, |(_, _, t)| t);
                    s.hosts.insert(room, Host { tell, gone: gone.clone(), claim, token, addr: None, tunnels, serial });
                    s.host_tokens.insert(token, room);
                    Ok((claim, serial))
                }
            }
        };
        let (claim, serial) = match admitted {
            Ok(a) => a,
            Err(kind) => {
                let _ = write_frame(&mut writer, &ToClient::Error(kind).encode()).await;
                return;
            }
        };
        log::debug!("a room is hosted now");
        if write_frame(&mut writer, &ToClient::Hosting { token, claim }.encode()).await.is_ok() {
            let (said, mut heard) = mpsc::channel(8);
            let reading = tokio::spawn(read_until_tunnel(reader, said, IDLE_TIMEOUT));
            loop {
                let msg = tokio::select! {
                    msg = told.recv() => match msg {
                        Some(msg) => msg,
                        None => break,
                    },
                    msg = heard.recv() => match msg {
                        Some(ToServer::Ping { client_time }) => ToClient::Pong { client_time, server_time: self.now_us() },
                        _ => break,
                    },
                    () = gone.notified() => break,
                };
                if write_frame(&mut writer, &msg.encode()).await.is_err() {
                    break;
                }
            }
            reading.abort();
        }
        let mut s = self.lock();
        if s.hosts.get(&room).is_some_and(|h| h.serial == serial) {
            s.hosts.remove(&room);
        }
        s.host_tokens.remove(&token);
    }

    /// A guest of a hosted room: introduced to its host, or carried through a tunnel.
    async fn guest(&self, reader: OwnedReadHalf, mut writer: OwnedWriteHalf, room: RoomId) {
        let Some(token) = random::<16>() else { return };
        let (tell, mut told) = mpsc::channel(TELL);
        let admitted = {
            let mut s = self.lock();
            if s.intros.len() >= PENDING_PER_ROOM * self.limits.max_rooms {
                false
            } else {
                s.intros.insert(token, Intro { room, tell, addr: None, introduced: false });
                true
            }
        };
        if !admitted {
            let _ = write_frame(&mut writer, &ToClient::Error(ErrorKind::ServerFull).encode()).await;
            return;
        }
        let (said, mut heard) = mpsc::channel(8);
        let mut reading = tokio::spawn(read_until_tunnel(reader, said, INTRO_IDLE));
        let deadline = tokio::time::sleep(INTRO_LIFETIME);
        tokio::pin!(deadline);
        let mut tunnel = false;
        if write_frame(&mut writer, &ToClient::Hosted { token }.encode()).await.is_ok() {
            loop {
                let msg = tokio::select! {
                    msg = told.recv() => match msg {
                        Some(msg) => msg,
                        None => break,
                    },
                    msg = heard.recv() => match msg {
                        Some(ToServer::Ping { client_time }) => ToClient::Pong { client_time, server_time: self.now_us() },
                        Some(ToServer::Tunnel) => {
                            tunnel = true;
                            break;
                        }
                        _ => break,
                    },
                    () = &mut deadline => break,
                };
                if write_frame(&mut writer, &msg.encode()).await.is_err() {
                    break;
                }
            }
        }
        self.lock().intros.remove(&token);
        if !tunnel {
            reading.abort();
            return;
        }
        // the reader stops right after `Tunnel` and hands the socket back
        if let Ok(Some(reader)) = (&mut reading).await {
            self.tunnel(room, reader, writer).await;
        }
    }

    /// Asks the host of `room` to take a tunnel, and carries the bytes once it does.
    async fn tunnel(&self, room: RoomId, reader: OwnedReadHalf, writer: OwnedWriteHalf) {
        let Some(id) = random::<8>().map(u64::from_be_bytes) else { return };
        let (take, taken) = oneshot::channel();
        let tell = {
            let mut s = self.lock();
            let pending = s.dials.len();
            let Some(host) = s.hosts.get_mut(&room) else { return };
            if host.tunnels >= self.limits.max_members || pending >= PENDING_PER_ROOM * self.limits.max_rooms {
                return;
            }
            host.tunnels += 1;
            let tell = host.tell.clone();
            s.dials.insert(id, Dial { take });
            tell
        };
        let _ = tell.try_send(ToClient::Dial { id });
        let got = timeout(DIAL_WAIT, taken).await;
        let carried = matches!(got, Ok(Ok(_)));
        if let Ok(Ok((host_r, host_w))) = got {
            log::debug!("a tunnel is open");
            let rate = self.limits.bytes_per_sec as usize;
            tokio::select! {
                () = pipe(reader, host_w, rate) => {}
                () = pipe(host_r, writer, rate) => {}
            }
        }
        let mut s = self.lock();
        s.dials.remove(&id);
        if let Some(host) = s.hosts.get_mut(&room) {
            host.tunnels = host.tunnels.saturating_sub(1);
        }
        if carried {
            // the host's end of it (see `connection`)
            s.connections = s.connections.saturating_sub(1);
        }
    }

    /// A message for one member only.
    fn say(&self, room: RoomId, member: u32, msg: &ToClient) {
        let s = self.lock();
        if let Some(m) = s.rooms.get(&room).and_then(|r| r.members.get(&member)) {
            let _ = m.outbox.try_send(Arc::new(msg.encode()));
        }
    }

    fn leave(&self, room: RoomId, member: u32) {
        let mut s = self.lock();
        let Some(r) = s.rooms.get_mut(&room) else { return };
        if let Some(m) = r.members.remove(&member) {
            m.gone.notify_one();
            r.seq += 1;
            broadcast(r, &ToClient::Left { seq: r.seq, member });
        }
        if r.members.is_empty() {
            s.rooms.remove(&room);
        }
    }
}

/// Sends `msg` to everyone in the room. Members whose outbox is full are dropped, and the others
/// hear that they left.
fn broadcast(room: &mut Room, msg: &ToClient) {
    let mut pending = VecDeque::from([Arc::new(msg.encode())]);
    // every message after the first drops a member, so this ends
    while let Some(frame) = pending.pop_front() {
        let slow: Vec<u32> = room.members.iter().filter(|(_, m)| m.outbox.try_send(frame.clone()).is_err()).map(|(&no, _)| no).collect();
        for no in slow {
            if let Some(m) = room.members.remove(&no) {
                log::debug!("member {no} does not keep up, dropping it");
                m.gone.notify_one();
                room.seq += 1;
                pending.push_back(Arc::new(ToClient::Left { seq: room.seq, member: no }.encode()));
            }
        }
    }
}

/// Tells a guest where its host is and the host where its guest is, once both are known.
fn introduce(host: &Host, intro: &mut Intro) {
    let (Some(host_addr), Some(guest_addr)) = (host.addr, intro.addr) else { return };
    if intro.introduced {
        return;
    }
    intro.introduced = true;
    let _ = intro.tell.try_send(ToClient::Peer { addr: host_addr });
    let _ = host.tell.try_send(ToClient::Incoming { addr: guest_addr });
}

/// Reads messages into `said` until `Tunnel` (then hands the socket back), silence, an error or
/// garbage.
async fn read_until_tunnel(mut reader: OwnedReadHalf, said: mpsc::Sender<ToServer>, idle: Duration) -> Option<OwnedReadHalf> {
    loop {
        let body = timeout(idle, read_frame(&mut reader)).await.ok()?.ok()?;
        let msg = ToServer::decode(&body)?;
        let tunnel = matches!(msg, ToServer::Tunnel);
        said.send(msg).await.ok()?;
        if tunnel {
            return Some(reader);
        }
    }
}

/// Copies one way of a tunnel at most `rate` bytes a second, until either end closes or nothing
/// came for a while.
async fn pipe(mut from: OwnedReadHalf, mut to: OwnedWriteHalf, rate: usize) {
    let mut buf = vec![0u8; 16 << 10];
    let mut window = Instant::now();
    let mut used = 0usize;
    loop {
        let n = match timeout(TUNNEL_IDLE, from.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => n,
            _ => break,
        };
        if window.elapsed() >= Duration::from_secs(1) {
            window = Instant::now();
            used = 0;
        }
        used += n;
        if used > rate {
            // over the limit: hold back until the next second
            tokio::time::sleep(Duration::from_secs(1).saturating_sub(window.elapsed())).await;
            window = Instant::now();
            used = n;
        }
        if to.write_all(&buf[..n]).await.is_err() {
            break;
        }
    }
    let _ = to.shutdown().await;
}

/// Writes a member's outbox to its socket until the relay drops the member or the socket fails.
async fn write_out(mut writer: OwnedWriteHalf, mut inbox: mpsc::Receiver<Arc<Vec<u8>>>, gone: Arc<Notify>) {
    while let Some(frame) = inbox.recv().await {
        if write_frame(&mut writer, &frame).await.is_err() {
            gone.notify_one();
            return;
        }
    }
}

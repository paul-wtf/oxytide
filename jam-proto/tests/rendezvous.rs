//! Introducing a guest to the host of a direct jam, and the tunnel when that fails: over real
//! loopback sockets.

use std::net::{SocketAddr, SocketAddrV4};
use std::time::Duration;

use jam_proto::frame::{probe, read_frame, write_frame, ErrorKind, RoomId, Token, ToClient, ToServer, PROTO_VERSION};
use jam_proto::relay::{Limits, Relay};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::timeout;

const ROOM: RoomId = [42; 16];
const NO_CLAIM: Token = [0; 16];

/// A relay listening on TCP and UDP on the same loopback port.
async fn start(limits: Limits) -> (Relay, SocketAddr) {
    loop {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // the same port for UDP may be taken by chance: try another
        let Ok(udp) = UdpSocket::bind(addr).await else { continue };
        let relay = Relay::new(limits);
        let r = relay.clone();
        tokio::spawn(async move { r.serve(listener).await });
        let r = relay.clone();
        tokio::spawn(async move { r.serve_udp(udp).await });
        return (relay, addr);
    }
}

struct Client {
    r: OwnedReadHalf,
    w: OwnedWriteHalf,
}

impl Client {
    async fn connect(addr: SocketAddr) -> Self {
        let (r, w) = TcpStream::connect(addr).await.unwrap().into_split();
        Self { r, w }
    }
    async fn send(&mut self, m: ToServer) {
        write_frame(&mut self.w, &m.encode()).await.unwrap();
    }
    /// The next message, or `None` once the relay closed the connection.
    async fn next(&mut self) -> Option<ToClient> {
        let body = timeout(Duration::from_secs(10), read_frame(&mut self.r)).await.expect("the relay answers in time").ok()?;
        Some(ToClient::decode(&body).expect("the relay sends valid messages"))
    }
    /// The next message that is not a `Seen`.
    async fn next_but_seen(&mut self) -> Option<ToClient> {
        loop {
            match self.next().await? {
                ToClient::Seen { .. } => {}
                other => return Some(other),
            }
        }
    }
    async fn host(addr: SocketAddr, room: RoomId, claim: Token) -> (Self, ToClient) {
        let mut c = Self::connect(addr).await;
        c.send(ToServer::Host { room, claim }).await;
        let first = c.next().await.expect("an answer to host");
        (c, first)
    }
    async fn hosting(addr: SocketAddr, room: RoomId) -> (Self, Token, Token) {
        let (c, first) = Self::host(addr, room, NO_CLAIM).await;
        let ToClient::Hosting { token, claim } = first else { panic!("not hosting: {first:?}") };
        (c, token, claim)
    }
    async fn guest(addr: SocketAddr, room: RoomId) -> (Self, Token) {
        let mut c = Self::connect(addr).await;
        c.send(ToServer::Hello { version: PROTO_VERSION, room, create: false }).await;
        let first = c.next().await.expect("an answer to hello");
        let ToClient::Hosted { token } = first else { panic!("not told hosted: {first:?}") };
        (c, token)
    }
}

/// A UDP socket that probes the relay with `token` (a few times, as packets may get lost).
async fn prober(relay: SocketAddr, token: &Token) -> (UdpSocket, SocketAddrV4) {
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let SocketAddr::V4(me) = s.local_addr().unwrap() else { unreachable!() };
    for _ in 0..3 {
        s.send_to(&probe(token), relay).await.unwrap();
    }
    (s, me)
}

#[tokio::test]
async fn a_host_is_told_its_token() {
    let (relay, addr) = start(Limits::default()).await;
    let (_host, token, claim) = Client::hosting(addr, ROOM).await;
    assert_ne!(token, [0; 16]);
    assert_ne!(claim, [0; 16]);
    assert_eq!(relay.stats().0, 1, "a hosted room counts as a room");
}

#[tokio::test]
async fn a_guest_of_a_hosted_room_is_told_so() {
    let (_relay, addr) = start(Limits::default()).await;
    let (_host, host_token, _) = Client::hosting(addr, ROOM).await;
    let (_guest, token) = Client::guest(addr, ROOM).await;
    assert_ne!(token, host_token);
    // nobody may open a relay room under a hosted room's id
    let mut c = Client::connect(addr).await;
    c.send(ToServer::Hello { version: PROTO_VERSION, room: ROOM, create: true }).await;
    assert_eq!(c.next().await, Some(ToClient::Error(ErrorKind::RoomExists)));
}

#[tokio::test]
async fn probes_introduce_guest_and_host() {
    let (_relay, addr) = start(Limits::default()).await;
    let (mut host, host_token, _) = Client::hosting(addr, ROOM).await;
    let (_hs, host_addr) = prober(addr, &host_token).await;
    assert_eq!(host.next().await, Some(ToClient::Seen { addr: host_addr }));
    let (mut guest, token) = Client::guest(addr, ROOM).await;
    let (_gs, guest_addr) = prober(addr, &token).await;
    assert_eq!(guest.next().await, Some(ToClient::Seen { addr: guest_addr }));
    assert_eq!(guest.next_but_seen().await, Some(ToClient::Peer { addr: host_addr }));
    assert_eq!(host.next_but_seen().await, Some(ToClient::Incoming { addr: guest_addr }));
}

#[tokio::test]
async fn a_guest_probing_first_is_introduced_once_the_host_probes() {
    let (_relay, addr) = start(Limits::default()).await;
    let (mut host, host_token, _) = Client::hosting(addr, ROOM).await;
    let (mut guest, token) = Client::guest(addr, ROOM).await;
    let (_gs, guest_addr) = prober(addr, &token).await;
    assert_eq!(guest.next().await, Some(ToClient::Seen { addr: guest_addr }));
    let (_hs, host_addr) = prober(addr, &host_token).await;
    assert_eq!(guest.next_but_seen().await, Some(ToClient::Peer { addr: host_addr }));
    assert_eq!(host.next_but_seen().await, Some(ToClient::Incoming { addr: guest_addr }));
}

/// The host's side of a tunnel: waits for `Dial`, accepts it, and returns the tunnel.
async fn accept_dial(host: &mut Client, addr: SocketAddr) -> TcpStream {
    let Some(ToClient::Dial { id }) = host.next_but_seen().await else { panic!("no dial") };
    let mut t = TcpStream::connect(addr).await.unwrap();
    write_frame(&mut t, &ToServer::Accept { id }.encode()).await.unwrap();
    t
}

#[tokio::test]
async fn a_tunnel_carries_bytes_both_ways() {
    let (_relay, addr) = start(Limits::default()).await;
    let (mut host, _, _) = Client::hosting(addr, ROOM).await;
    let (mut guest, _) = Client::guest(addr, ROOM).await;
    guest.send(ToServer::Tunnel).await;
    guest.w.write_all(b"to the host").await.unwrap();
    let mut t = accept_dial(&mut host, addr).await;
    let mut got = [0u8; 11];
    timeout(Duration::from_secs(5), t.read_exact(&mut got)).await.unwrap().unwrap();
    assert_eq!(&got, b"to the host");
    t.write_all(b"to the guest").await.unwrap();
    let mut back = [0u8; 12];
    timeout(Duration::from_secs(5), guest.r.read_exact(&mut back)).await.unwrap().unwrap();
    assert_eq!(&back, b"to the guest");
    // one side gone: the other's end closes
    drop(t);
    let mut rest = Vec::new();
    let n = timeout(Duration::from_secs(5), guest.r.read_to_end(&mut rest)).await.unwrap().unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn tunnels_do_not_count_against_the_hosts_address() {
    let limits = Limits { max_per_ip: 6, ..Limits::default() };
    let (_relay, addr) = start(limits).await;
    let (mut host, _, _) = Client::hosting(addr, ROOM).await;
    // everyone is on 127.0.0.1: host control + 4 guests + 4 accepted tunnels = 9 > 6
    let mut keep = Vec::new();
    for i in 0..4u8 {
        let (mut guest, _) = Client::guest(addr, ROOM).await;
        guest.send(ToServer::Tunnel).await;
        guest.w.write_all(&[i]).await.unwrap();
        let mut t = accept_dial(&mut host, addr).await;
        let mut b = [0u8; 1];
        timeout(Duration::from_secs(5), t.read_exact(&mut b)).await.unwrap().unwrap();
        assert_eq!(b, [i]);
        keep.push((guest, t));
    }
}

#[tokio::test]
async fn a_tunnel_without_a_host_answer_is_closed() {
    let (_relay, addr) = start(Limits::default()).await;
    let (mut host, _, _) = Client::hosting(addr, ROOM).await;
    let (mut guest, _) = Client::guest(addr, ROOM).await;
    guest.send(ToServer::Tunnel).await;
    assert!(matches!(host.next_but_seen().await, Some(ToClient::Dial { .. })));
    // the host never accepts: the guest's connection ends after the dial expires
    let mut rest = Vec::new();
    let n = timeout(Duration::from_secs(10), guest.r.read_to_end(&mut rest)).await.expect("closed in time");
    assert!(n.is_ok());
}

#[tokio::test]
async fn an_accept_nobody_dialed_is_refused() {
    let (_relay, addr) = start(Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.send(ToServer::Accept { id: 12345 }).await;
    assert_eq!(c.next().await, None);
}

#[tokio::test]
async fn a_second_host_needs_the_claim() {
    let (_relay, addr) = start(Limits::default()).await;
    let (mut first, _, claim) = Client::hosting(addr, ROOM).await;
    let (_, answer) = Client::host(addr, ROOM, NO_CLAIM).await;
    assert_eq!(answer, ToClient::Error(ErrorKind::HostTaken));
    let (_, answer) = Client::host(addr, ROOM, [9; 16]).await;
    assert_eq!(answer, ToClient::Error(ErrorKind::HostTaken));
    let (_again, answer) = Client::host(addr, ROOM, claim).await;
    assert!(matches!(answer, ToClient::Hosting { claim: c, .. } if c == claim), "{answer:?}");
    // the one it replaced is let go
    assert_eq!(first.next_but_seen().await, None);
}

#[tokio::test]
async fn a_room_is_hosted_no_longer_once_its_host_is_gone() {
    let (_relay, addr) = start(Limits::default()).await;
    let (host, _, _) = Client::hosting(addr, ROOM).await;
    drop(host);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut c = Client::connect(addr).await;
    c.send(ToServer::Hello { version: PROTO_VERSION, room: ROOM, create: false }).await;
    assert_eq!(c.next().await, Some(ToClient::Error(ErrorKind::NoSuchRoom)));
}

#[tokio::test]
async fn a_hosted_room_wins_over_a_leftover_relay_room() {
    let (_relay, addr) = start(Limits::default()).await;
    let mut member = Client::connect(addr).await;
    member.send(ToServer::Hello { version: PROTO_VERSION, room: ROOM, create: true }).await;
    assert!(matches!(member.next().await, Some(ToClient::Welcome { .. })));
    let (_host, _, _) = Client::hosting(addr, ROOM).await;
    let (_guest, _) = Client::guest(addr, ROOM).await;
}

#[tokio::test]
async fn probes_past_the_limit_are_ignored() {
    let limits = Limits { max_probes_per_ip: 3, ..Limits::default() };
    let (_relay, addr) = start(limits).await;
    let (mut host, host_token, _) = Client::hosting(addr, ROOM).await;
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for _ in 0..10 {
        s.send_to(&probe(&host_token), addr).await.unwrap();
    }
    let mut seen = 0;
    while let Ok(Some(m)) = timeout(Duration::from_millis(500), host.next()).await {
        assert!(matches!(m, ToClient::Seen { .. }));
        seen += 1;
    }
    assert!((1..=3).contains(&seen), "{seen} answered");
}

#[tokio::test]
async fn the_server_never_answers_a_probe() {
    let (_relay, addr) = start(Limits::default()).await;
    let (_host, host_token, _) = Client::hosting(addr, ROOM).await;
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    s.send_to(&probe(&host_token), addr).await.unwrap();
    s.send_to(b"anything else", addr).await.unwrap();
    let mut buf = [0u8; 64];
    assert!(timeout(Duration::from_millis(300), s.recv_from(&mut buf)).await.is_err());
}

#[tokio::test]
// (it sends from 127.0.0.2 to 127.0.0.4: only Linux has all of 127/8 on its loopback)
#[cfg_attr(not(target_os = "linux"), ignore = "needs 127.0.0.2 to 127.0.0.4 on the loopback")]
async fn probes_from_more_addresses_than_it_keeps_track_of_are_ignored() {
    let limits = Limits { max_probers: 2, ..Limits::default() };
    let (_relay, addr) = start(limits).await;
    let (mut host, host_token, _) = Client::hosting(addr, ROOM).await;
    // two others probe first (with tokens nobody holds), filling what this second is kept of
    for ip in ["127.0.0.2", "127.0.0.3"] {
        let s = UdpSocket::bind((ip, 0)).await.unwrap();
        s.send_to(&probe(&[7; 16]), addr).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let s = UdpSocket::bind("127.0.0.4:0").await.unwrap();
    s.send_to(&probe(&host_token), addr).await.unwrap();
    assert!(timeout(Duration::from_millis(300), host.next()).await.is_err(), "a third address was heard");
    // the next second it is heard again
    tokio::time::sleep(Duration::from_millis(1000)).await;
    s.send_to(&probe(&host_token), addr).await.unwrap();
    assert!(matches!(timeout(Duration::from_secs(2), host.next()).await, Ok(Some(ToClient::Seen { .. }))));
}

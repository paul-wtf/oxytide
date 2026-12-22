//! The relay over real loopback sockets.

use std::net::SocketAddr;
use std::time::Duration;

use jam_proto::frame::{read_frame, write_frame, ErrorKind, RoomId, ToClient, ToServer, PROTO_VERSION};
use jam_proto::relay::{Limits, Relay};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

async fn start(limits: Limits) -> (Relay, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let relay = Relay::new(limits);
    let r = relay.clone();
    tokio::spawn(async move { r.serve(listener).await });
    (relay, addr)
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
    async fn hello(addr: SocketAddr, room: RoomId, create: bool) -> (Self, ToClient) {
        let mut c = Self::connect(addr).await;
        c.send(ToServer::Hello { version: PROTO_VERSION, room, create }).await;
        let first = c.next().await.expect("an answer to hello");
        (c, first)
    }
    /// Joins and reads the welcome and its own `Joined`.
    async fn member(addr: SocketAddr, room: RoomId, create: bool) -> (Self, u32) {
        let (mut c, first) = Self::hello(addr, room, create).await;
        let ToClient::Welcome { member, .. } = first else { panic!("not welcomed: {first:?}") };
        assert!(matches!(c.next().await, Some(ToClient::Joined { member: m, .. }) if m == member));
        (c, member)
    }
    /// Skips `Joined`/`Left` and returns the next delivery.
    async fn delivery(&mut self) -> Option<(u64, u32, Vec<u8>)> {
        loop {
            match self.next().await? {
                ToClient::Deliver { seq, from, data } => return Some((seq, from, data)),
                ToClient::Joined { .. } | ToClient::Left { .. } | ToClient::Pong { .. } => {}
                other => panic!("unexpected {other:?}"),
            }
        }
    }
}

const ROOM: RoomId = [42; 16];

async fn wait_for(cond: impl Fn() -> bool) {
    for _ in 0..250 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("condition not met within 5 s");
}

#[tokio::test]
async fn messages_reach_everyone_in_one_order() {
    let (_relay, addr) = start(Limits::default()).await;
    let (mut a, _) = Client::member(addr, ROOM, true).await;
    let (mut b, _) = Client::member(addr, ROOM, false).await;
    let (mut c, _) = Client::member(addr, ROOM, false).await;
    let (mut aw, mut bw) = (a.w, b.w);
    let send_a = tokio::spawn(async move {
        for i in 0..20u8 {
            write_frame(&mut aw, &ToServer::Send(vec![b'a', i]).encode()).await.unwrap();
        }
        aw
    });
    let send_b = tokio::spawn(async move {
        for i in 0..20u8 {
            write_frame(&mut bw, &ToServer::Send(vec![b'b', i]).encode()).await.unwrap();
        }
        bw
    });
    a.w = send_a.await.unwrap();
    b.w = send_b.await.unwrap();
    let mut seen = Vec::new();
    for client in [&mut a, &mut b, &mut c] {
        let mut got = Vec::new();
        for _ in 0..40 {
            got.push(client.delivery().await.expect("all 40 arrive"));
        }
        assert!(got.windows(2).all(|w| w[0].0 < w[1].0), "seq rises");
        seen.push(got);
    }
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[1], seen[2]);
}

#[tokio::test]
async fn joining_a_missing_room_says_so() {
    let (_relay, addr) = start(Limits::default()).await;
    let (mut c, first) = Client::hello(addr, ROOM, false).await;
    assert_eq!(first, ToClient::Error(ErrorKind::NoSuchRoom));
    assert_eq!(c.next().await, None);
}

#[tokio::test]
async fn creating_an_existing_room_says_so() {
    let (_relay, addr) = start(Limits::default()).await;
    let (_a, _) = Client::member(addr, ROOM, true).await;
    let (_, first) = Client::hello(addr, ROOM, true).await;
    assert_eq!(first, ToClient::Error(ErrorKind::RoomExists));
}

#[tokio::test]
async fn a_full_room_turns_people_away() {
    let (_relay, addr) = start(Limits { max_members: 2, ..Limits::default() }).await;
    let (_a, _) = Client::member(addr, ROOM, true).await;
    let (_b, _) = Client::member(addr, ROOM, false).await;
    let (_, first) = Client::hello(addr, ROOM, false).await;
    assert_eq!(first, ToClient::Error(ErrorKind::RoomFull));
}

#[tokio::test]
async fn too_many_rooms_are_refused() {
    let (_relay, addr) = start(Limits { max_rooms: 1, ..Limits::default() }).await;
    let (_a, _) = Client::member(addr, ROOM, true).await;
    let (_, first) = Client::hello(addr, [1; 16], true).await;
    assert_eq!(first, ToClient::Error(ErrorKind::ServerFull));
}

#[tokio::test]
async fn a_silent_connection_is_dropped() {
    let (relay, addr) = start(Limits::default()).await;
    let (mut quiet, quiet_no) = Client::member(addr, ROOM, true).await;
    let (mut talker, _) = Client::member(addr, ROOM, false).await;
    // the talker pings, the quiet one says nothing for longer than the idle limit
    let pinger = tokio::spawn(async move {
        let mut left = None;
        for i in 0..80 {
            talker.send(ToServer::Ping { client_time: i }).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            while let Ok(Ok(body)) = timeout(Duration::from_millis(1), read_frame(&mut talker.r)).await {
                if let Some(ToClient::Left { member, .. }) = ToClient::decode(&body) {
                    left = Some(member);
                }
            }
            if left.is_some() {
                break;
            }
        }
        // kept, so the room stays
        (left, talker)
    });
    // the quiet one is closed
    loop {
        match quiet.next().await {
            None => break,
            Some(ToClient::Joined { .. }) => {}
            Some(other) => panic!("unexpected {other:?}"),
        }
    }
    let (left, _talker) = pinger.await.unwrap();
    assert_eq!(left, Some(quiet_no));
    // the connection itself is let go after a moment of reading on (see `LINGER`)
    wait_for(|| relay.stats() == (1, 1)).await;
}

#[tokio::test]
async fn flooding_is_cut_off() {
    let (_relay, addr) = start(Limits { frames_per_sec: 50, ..Limits::default() }).await;
    let (mut c, _) = Client::member(addr, ROOM, true).await;
    for i in 0..200u8 {
        // the relay may close the socket while we still write
        if write_frame(&mut c.w, &ToServer::Send(vec![i]).encode()).await.is_err() {
            break;
        }
    }
    let mut limited = false;
    while let Some(m) = c.next().await {
        if m == ToClient::Error(ErrorKind::RateLimited) {
            limited = true;
        }
    }
    assert!(limited);
}

#[tokio::test]
async fn too_many_connections_from_one_address_are_refused() {
    let (_relay, addr) = start(Limits { max_per_ip: 2, ..Limits::default() }).await;
    let (_a, _) = Client::member(addr, ROOM, true).await;
    let (_b, _) = Client::member(addr, ROOM, false).await;
    let mut c = Client::connect(addr).await;
    assert_eq!(c.next().await, Some(ToClient::Error(ErrorKind::ServerFull)));
}

#[tokio::test]
async fn the_room_goes_when_the_last_one_leaves() {
    let (relay, addr) = start(Limits::default()).await;
    {
        let (_a, _) = Client::member(addr, ROOM, true).await;
        let (_b, _) = Client::member(addr, ROOM, false).await;
    }
    wait_for(|| relay.stats() == (0, 0)).await;
    let (_, first) = Client::hello(addr, ROOM, false).await;
    assert_eq!(first, ToClient::Error(ErrorKind::NoSuchRoom));
}

#[tokio::test]
async fn old_and_new_clients_are_told() {
    let (_relay, addr) = start(Limits::default()).await;
    let mut old = Client::connect(addr).await;
    old.send(ToServer::Hello { version: PROTO_VERSION - 1, room: ROOM, create: true }).await;
    assert_eq!(old.next().await, Some(ToClient::Error(ErrorKind::TooOld)));
    let mut new = Client::connect(addr).await;
    new.send(ToServer::Hello { version: PROTO_VERSION + 1, room: ROOM, create: true }).await;
    assert_eq!(new.next().await, Some(ToClient::Error(ErrorKind::TooNew)));
}

#[tokio::test]
async fn others_hear_who_comes_and_goes() {
    let (_relay, addr) = start(Limits::default()).await;
    let (mut a, _) = Client::member(addr, ROOM, true).await;
    let (b, b_no) = Client::member(addr, ROOM, false).await;
    let joined = a.next().await;
    assert!(matches!(joined, Some(ToClient::Joined { member, .. }) if member == b_no));
    drop(b);
    let left = a.next().await;
    assert!(matches!(left, Some(ToClient::Left { member, .. }) if member == b_no));
}

#[tokio::test]
async fn pings_are_answered_with_the_relay_clock() {
    let (relay, addr) = start(Limits::default()).await;
    let (mut a, _) = Client::member(addr, ROOM, true).await;
    a.send(ToServer::Ping { client_time: 77 }).await;
    let Some(ToClient::Pong { client_time, server_time }) = a.next().await else { panic!("no pong") };
    assert_eq!(client_time, 77);
    assert!(server_time <= relay.now_us());
}

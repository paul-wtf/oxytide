//! The relay: rooms by id, members by number, and one order for everything said in a room.
//!
//! It forwards sealed data and knows nothing about what is in it. Everything it holds is bounded
//! (see [`Limits`]); a client that does not keep up or talks too much is cut off.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};
use tokio::time::timeout;

use crate::frame::{read_frame, write_frame, ErrorKind, RoomId, ToClient, ToServer, PROTO_VERSION};

/// How long a new connection has to say hello, and how long anyone may stay silent.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const IDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// Messages waiting for one client; a client this far behind is dropped.
const OUTBOX: usize = 256;
/// How long a closed connection is still read from (see `connection`).
const LINGER: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_rooms: usize,
    pub max_members: usize,
    pub max_per_ip: usize,
    pub frames_per_sec: u32,
    pub bytes_per_sec: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self { max_rooms: 256, max_members: 16, max_per_ip: 8, frames_per_sec: 50, bytes_per_sec: 2 << 20 }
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

#[derive(Default)]
struct State {
    rooms: HashMap<RoomId, Room>,
    per_ip: HashMap<IpAddr, usize>,
    connections: usize,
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
        (s.rooms.len(), s.connections)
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
        if let Some((room, member)) = self.join(&mut reader, writer).await {
            self.listen(&mut reader, room, member).await;
            self.leave(room, member);
            log::debug!("member {member} from {ip} left");
        }
        // Closing a socket with unread data resets it, and the reset throws away what the peer
        // has not read yet (such as why it was cut off). Read on for a moment first.
        let _ = timeout(LINGER, async {
            let mut sink = [0u8; 4096];
            while matches!(tokio::io::AsyncReadExt::read(&mut reader, &mut sink).await, Ok(n) if n > 0) {}
        })
        .await;
        let mut s = self.lock();
        s.connections = s.connections.saturating_sub(1);
        if let Some(n) = s.per_ip.get_mut(&ip) {
            *n -= 1;
            if *n == 0 {
                s.per_ip.remove(&ip);
            }
        }
    }

    /// Reads the hello and puts the connection in its room; `None` if that did not work out.
    async fn join(&self, reader: &mut OwnedReadHalf, mut writer: OwnedWriteHalf) -> Option<(RoomId, u32)> {
        let body = timeout(HELLO_TIMEOUT, read_frame(reader)).await.ok()?.ok()?;
        let Some(ToServer::Hello { version, room, create }) = ToServer::decode(&body) else { return None };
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

/// Writes a member's outbox to its socket until the relay drops the member or the socket fails.
async fn write_out(mut writer: OwnedWriteHalf, mut inbox: mpsc::Receiver<Arc<Vec<u8>>>, gone: Arc<Notify>) {
    while let Some(frame) = inbox.recv().await {
        if write_frame(&mut writer, &frame).await.is_err() {
            gone.notify_one();
            return;
        }
    }
}

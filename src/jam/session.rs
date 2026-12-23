//! A jam session on a thread of its own: the connection to the relay (a jam server, or in a LAN
//! jam the creator's app), sealing and opening messages, keeping this app's copy of the room in
//! step, the room clock, reconnecting, and handing a new code round when someone is removed.
//!
//! The app talks to it through [`Jam`]: commands in, events out, both bounded. The room itself
//! is not queued: the newest copy waits in one slot, so a busy window never falls behind.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use jam_proto::frame::{read_frame, write_frame, ErrorKind, RoomId, ToClient, ToServer, DEFAULT_PORT, MAX_FRAME, PROTO_VERSION};
use jam_proto::relay::{Limits, Relay};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::clock::{Clock, ClockView};
use super::code::Code;
use super::direct::{self, Allowed, GuestLink, HostError, HostLink, Path};
use super::lan;
use super::room::{Op, Play, Room, Settings};
use super::seal::{Identity, Opener, Sealer, SenderId};

const TICK: Duration = Duration::from_millis(50);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a newcomer waits for the coordinator's snapshot before it asks again.
const SNAPSHOT_WAIT: Duration = Duration::from_secs(5);
/// What a newcomer keeps of what happens before its snapshot comes.
const MAX_BUFFERED: usize = 4096;
/// Reconnect attempts: after these delays, then every 10 s, for at most 2 min (15 s for someone
/// in a LAN jam, whose host is gone for good when it does not answer).
const RETRY_MS: [u64; 5] = [500, 1000, 2000, 4000, 8000];
const RETRY_LATER: Duration = Duration::from_secs(10);
const GIVE_UP: Duration = Duration::from_secs(120);
const LAN_GIVE_UP: Duration = Duration::from_secs(15);
/// The coordinator says nothing new until its last message came back, or this long.
const ECHO_WAIT: Duration = Duration::from_secs(2);
/// Latency changes go out at most this often, and only when larger than the step.
const LATENCY_EVERY: Duration = Duration::from_secs(10);
const LATENCY_STEP_MS: u32 = 10;
/// The first pings go out quickly, so that the room clock is good from the start.
const FAST_PINGS: u32 = 5;
const FAST_PING: Duration = Duration::from_millis(200);
const PING: Duration = Duration::from_secs(1);
/// A connection left behind (after a kick) is read on this long, so what was said in it arrives.
const LINGER: Duration = Duration::from_secs(2);
/// Messages larger than this are compressed; none unpacks to more than the limit.
const COMPRESS_FROM: usize = 1024;
const MAX_UNPACKED: usize = 16 << 20;
/// The room clock moved by more than this across a reconnect: the relay was restarted.
const CLOCK_JUMP_US: u128 = 1_000_000;
/// Rooms a LAN host answers for (the old one stays a moment after a kick).
const LAN_ROOMS: usize = 2;
/// How long a creator turning direct off waits for the server to let go of the hosted room.
const UNHOST_WAIT: Duration = Duration::from_secs(3);

pub enum Where {
    Lan,
    /// `host:port`; without a port, 7743.
    Server(String),
}

pub struct Start {
    pub place: Where,
    /// `None`: open a new room.
    pub code: Option<Code>,
    pub name: String,
    pub output_latency_ms: u32,
    pub offset_ms: i32,
    /// How the jam is reached (only for one this app opens).
    pub settings: Settings,
}

pub enum JamCmd {
    Op(Op),
    /// The creator changes how the jam is reached.
    Settings(Settings),
    /// The own output's latency and the local offset changed (ms).
    Latency { output_ms: u32, offset_ms: i32 },
    Kick(SenderId),
    Leave,
    /// Close the connection the hard way, as a broken network would.
    #[cfg(test)]
    DropConnection,
}

#[derive(Debug)]
pub enum JamEv {
    Opened { code: Code, lan: bool, me: SenderId },
    /// The room as it is now, after whatever just happened.
    Room { room: Arc<Room>, clock: ClockView },
    /// The connection is gone; reconnecting.
    Reconnecting,
    /// Someone was removed: this is the room's code now.
    NewCode(Code),
    /// How this app reaches the jam now: `None` through the server (or as the one it lives with).
    Path(Option<Path>),
    /// The jam server cannot do direct jams: the jam goes through it.
    DirectUnsupported,
    Kicked,
    /// The jam is over for this app (English text for the window).
    Ended(String),
    /// The jam could not be opened or joined (English text for the window).
    Failed(String),
}

type Latest = Arc<Mutex<Option<(Arc<Room>, ClockView)>>>;

/// The app's side of a session.
pub struct Jam {
    cmds: mpsc::Sender<JamCmd>,
    events: Receiver<JamEv>,
    latest: Latest,
}

impl Jam {
    /// Opens or joins a room on a thread of its own; what happens comes back as events.
    pub fn start(start: Start) -> Self {
        let (cmds, cmd_rx) = mpsc::channel(256);
        let (ev_tx, events) = sync_channel(256);
        let latest: Latest = Arc::default();
        let out = Out { tx: ev_tx, latest: latest.clone() };
        let spawned = std::thread::Builder::new().name("jam".into()).spawn(move || {
            match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt.block_on(run(start, cmd_rx, &out)),
                Err(e) => out.send(JamEv::Failed(format!("Could not start the jam ({e})"))),
            }
        });
        if let Err(e) = spawned {
            log::warn!("jam: no thread for the session: {e}");
        }
        Self { cmds, events, latest }
    }

    pub fn send(&self, cmd: JamCmd) {
        if self.cmds.try_send(cmd).is_err() {
            log::warn!("jam: the session does not keep up, a command was dropped");
        }
    }

    pub fn try_recv(&self) -> Option<JamEv> {
        if let Ok(ev) = self.events.try_recv() {
            return Some(ev);
        }
        let (room, clock) = self.latest.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        Some(JamEv::Room { room, clock })
    }
}

impl Drop for Jam {
    fn drop(&mut self) {
        // the session also leaves once this side is gone, should the queue be full
        let _ = self.cmds.try_send(JamCmd::Leave);
    }
}

/// The session's side of the events.
struct Out {
    tx: SyncSender<JamEv>,
    latest: Latest,
}

impl Out {
    fn send(&self, ev: JamEv) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(ev) {
            log::warn!("jam: the app does not keep up, an event was dropped");
        }
        crate::wake::wake();
    }

    fn room(&self, room: &Room, clock: ClockView) {
        *self.latest.lock().unwrap_or_else(PoisonError::into_inner) = Some((Arc::new(room.clone()), clock));
        crate::wake::wake();
    }

    fn clear(&self) {
        *self.latest.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

async fn run(start: Start, mut cmds: mpsc::Receiver<JamCmd>, out: &Out) {
    match Session::open(start, out).await {
        Ok(mut s) => s.serve(&mut cmds).await,
        Err(e) => out.send(JamEv::Failed(e)),
    }
}

// ------------------------------------------------------------------ messages

/// An op as it travels: JSON, compressed when large (a snapshot of a full queue).
fn encode(op: &Op) -> Option<Vec<u8>> {
    let json = serde_json::to_vec(op).ok()?;
    if json.len() < COMPRESS_FROM {
        let mut out = Vec::with_capacity(json.len() + 1);
        out.push(0);
        out.extend_from_slice(&json);
        return Some(out);
    }
    let packed = miniz_oxide::deflate::compress_to_vec(&json, 6);
    let mut out = Vec::with_capacity(packed.len() + 1);
    out.push(1);
    out.extend_from_slice(&packed);
    Some(out)
}

fn decode(data: &[u8]) -> Option<Op> {
    match data.split_first()? {
        (0, json) => serde_json::from_slice(json).ok(),
        (1, packed) => serde_json::from_slice(&miniz_oxide::inflate::decompress_to_vec_with_limit(packed, MAX_UNPACKED).ok()?).ok(),
        _ => None,
    }
}

/// `host:port`, `host`, `[v6]:port` or a bare address; the port defaults to 7743.
fn host_port(text: &str) -> (String, u16) {
    let text = text.trim();
    if let Ok(a) = text.parse::<SocketAddr>() {
        return (a.ip().to_string(), a.port());
    }
    let bare = text.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return (ip.to_string(), DEFAULT_PORT);
    }
    if let Some((host, port)) = text.rsplit_once(':') {
        if let Ok(port) = port.parse() {
            return (host.trim_start_matches('[').trim_end_matches(']').to_string(), port);
        }
    }
    (bare.to_string(), DEFAULT_PORT)
}

/// What the window says when the relay turns the app away.
fn refusal(r: &Refused) -> String {
    match r {
        Refused::Said(ErrorKind::NoSuchRoom) => "No room with this code on this server".into(),
        Refused::Said(ErrorKind::RoomExists) => "Could not open a room".into(),
        Refused::Said(ErrorKind::RoomFull) => "This jam is full".into(),
        Refused::Said(ErrorKind::ServerFull) => "The jam server is full right now".into(),
        Refused::Said(ErrorKind::TooOld) => "This version of Oxytide is too old for the jam server".into(),
        Refused::Said(ErrorKind::TooNew) => "The jam server is too old for this version of Oxytide".into(),
        Refused::Said(ErrorKind::RateLimited) => "The jam server turned the connection away".into(),
        Refused::Said(ErrorKind::HostTaken) => "Someone else already hosts this jam".into(),
        Refused::Unreachable(e) => format!("Could not reach the jam server ({e})"),
    }
}

fn random_sender() -> Result<SenderId, String> {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).map_err(|e| format!("Could not start the jam ({e})"))?;
    Ok(b)
}

/// A song playing by an old room clock goes on at the same spot by a new one.
fn retime(room: &mut Room, old_now: u64, new_now: u64) {
    match &mut room.play {
        Play::Playing { pos, at, .. } => {
            #[allow(clippy::cast_precision_loss, reason = "µs within a song")]
            let played = old_now.saturating_sub(*at) as f64 / 1e6;
            *pos += played;
            *at = new_now;
        }
        Play::Preparing { since, .. } => *since = new_now,
        Play::Paused { .. } | Play::Idle => {}
    }
}

// --------------------------------------------------------------- connection

#[derive(Clone)]
enum Target {
    Host(String, u16),
    Addr(SocketAddr),
}

impl Target {
    async fn connect(&self) -> std::io::Result<TcpStream> {
        match self {
            Self::Host(host, port) => TcpStream::connect((host.as_str(), *port)).await,
            Self::Addr(a) => TcpStream::connect(a).await,
        }
    }
}

/// Where a session's messages go: a TCP socket, a QUIC stream or a tunnel.
pub(super) type Writer = Box<dyn AsyncWrite + Send + Unpin>;

struct Conn {
    writer: Writer,
    frames: mpsc::Receiver<ToClient>,
    reader: JoinHandle<()>,
    member: u32,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

struct Welcome {
    member: u32,
    server_time: u64,
    members: Vec<u32>,
    /// When the hello went out and the welcome came, on the local clock (µs).
    sent: u64,
    received: u64,
}

enum Refused {
    Said(ErrorKind),
    Unreachable(String),
}

async fn read_into<R: AsyncRead + Send + Unpin + 'static>(mut r: R, tx: mpsc::Sender<ToClient>) {
    while let Ok(body) = read_frame(&mut r).await {
        let Some(msg) = ToClient::decode(&body) else {
            log::debug!("jam: the relay sent something unreadable");
            return;
        };
        if tx.send(msg).await.is_err() {
            return;
        }
    }
}

/// What a relay answered a hello with.
enum Answer {
    Room(Conn, Welcome),
    /// The room lives on its creator's computer; the connection is for being introduced.
    Hosted(jam_proto::frame::Token, OwnedReadHalf, OwnedWriteHalf),
}

async fn connect(to: &Target, room: RoomId, create: bool, clock: &Clock) -> Result<Answer, Refused> {
    let unreachable = |e: &dyn std::fmt::Display| Refused::Unreachable(e.to_string());
    let stream = match tokio::time::timeout(CONNECT_TIMEOUT, to.connect()).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return Err(unreachable(&e)),
        Err(_) => return Err(unreachable(&"no answer")),
    };
    let _ = stream.set_nodelay(true);
    let (mut r, mut w) = stream.into_split();
    let sent = clock.local_us(Instant::now());
    write_frame(&mut w, &ToServer::Hello { version: PROTO_VERSION, room, create }.encode()).await.map_err(|e| unreachable(&e))?;
    let body = match tokio::time::timeout(CONNECT_TIMEOUT, read_frame(&mut r)).await {
        Ok(Ok(b)) => b,
        Ok(Err(e)) => return Err(unreachable(&e)),
        Err(_) => return Err(unreachable(&"no answer")),
    };
    if let Some(ToClient::Hosted { token }) = ToClient::decode(&body) {
        return Ok(Answer::Hosted(token, r, w));
    }
    welcome(&body, r, Box::new(w), sent, clock).map(|(c, w)| Answer::Room(c, w))
}

/// How this app gets to rooms that live on their creator's computer.
struct Way {
    /// The QUIC connection to the host, kept for reconnects.
    link: Option<GuestLink>,
    /// Try punching through (off once it failed in this session: straight to the tunnel).
    punch: bool,
    /// Look on the local network too.
    lan: bool,
    path: Option<Path>,
    /// What the window was told last (`told_yet` once it was told anything).
    told: Option<Path>,
    told_yet: bool,
}

impl Way {
    fn new() -> Self {
        // (debug builds: `OXYTIDE_JAM_NO_PUNCH` tries the tunnel, as a NAT would make it;
        // `OXYTIDE_JAM_NO_LAN` does not look on the local network, for trying it on one computer)
        let off = |name: &str| cfg!(debug_assertions) && std::env::var_os(name).is_some();
        Self { link: None, punch: !off("OXYTIDE_JAM_NO_PUNCH"), lan: !off("OXYTIDE_JAM_NO_LAN"), path: None, told: None, told_yet: false }
    }
}

/// Joins (or opens) `room` at `to`, also when it lives on its creator's computer.
async fn join(to: &Target, room: RoomId, create: bool, clock: &Clock, way: &mut Way) -> Result<(Conn, Welcome), Refused> {
    match connect(to, room, create, clock).await? {
        Answer::Room(conn, w) => {
            way.link = None;
            way.path = None;
            Ok((conn, w))
        }
        Answer::Hosted(token, r, w) => {
            let reached = direct::reach((r, w), token, room, &mut way.link, way.punch, way.lan).await.map_err(Refused::Unreachable)?;
            if reached.path == Path::Tunnel {
                way.punch = false;
            }
            way.path = Some(reached.path);
            hello_over(reached.reader, reached.writer, room, false, clock).await
        }
    }
}

/// Says hello over a connection already made and reads the answer.
async fn hello_over<R: AsyncRead + Send + Unpin + 'static>(mut r: R, mut w: Writer, room: RoomId, create: bool, clock: &Clock) -> Result<(Conn, Welcome), Refused> {
    let unreachable = |e: &dyn std::fmt::Display| Refused::Unreachable(e.to_string());
    let sent = clock.local_us(Instant::now());
    write_frame(&mut w, &ToServer::Hello { version: PROTO_VERSION, room, create }.encode()).await.map_err(|e| unreachable(&e))?;
    let body = loop {
        let body = match tokio::time::timeout(CONNECT_TIMEOUT, read_frame(&mut r)).await {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => return Err(unreachable(&e)),
            Err(_) => return Err(unreachable(&"no answer")),
        };
        // (through the tunnel: what the server said while introducing comes first)
        if !matches!(ToClient::decode(&body), Some(ToClient::Seen { .. } | ToClient::Peer { .. })) {
            break body;
        }
    };
    welcome(&body, r, w, sent, clock)
}

/// The connection, if `body` is a welcome.
fn welcome<R: AsyncRead + Send + Unpin + 'static>(body: &[u8], r: R, w: Writer, sent: u64, clock: &Clock) -> Result<(Conn, Welcome), Refused> {
    let unreachable = |e: &dyn std::fmt::Display| Refused::Unreachable(e.to_string());
    let received = clock.local_us(Instant::now());
    match ToClient::decode(body) {
        Some(ToClient::Welcome { member, server_time, members, .. }) => {
            let (tx, frames) = mpsc::channel(1024);
            let reader = tokio::spawn(read_into(r, tx));
            Ok((Conn { writer: w, frames, reader, member }, Welcome { member, server_time, members, sent, received }))
        }
        Some(ToClient::Error(kind)) => Err(Refused::Said(kind)),
        _ => Err(unreachable(&"not a jam server")),
    }
}

/// Seals `op` and writes it; `false` if the connection failed.
async fn write_op(conn: &mut Conn, sealer: &mut Sealer, op: &Op) -> bool {
    let Some(plain) = encode(op) else { return true };
    let sealed = match sealer.seal(&plain) {
        Ok(s) => s,
        Err(e) => {
            log::warn!("jam: could not seal a message: {e}");
            return true;
        }
    };
    // the frame: a kind byte and the sealed message
    if sealed.len() + 1 > MAX_FRAME {
        log::warn!("jam: a message too large to send ({} bytes)", sealed.len());
        return true;
    }
    write_frame(&mut conn.writer, &ToServer::Send(sealed).encode()).await.is_ok()
}

async fn next_frame(conn: &mut Option<Conn>) -> Option<ToClient> {
    match conn {
        Some(c) => c.frames.recv().await,
        None => std::future::pending().await,
    }
}

/// A LAN jam's host: the relay in this app and the answers to who looks for it.
struct LanHost {
    rooms: lan::Rooms,
    relay: JoinHandle<()>,
    answer: Option<JoinHandle<()>>,
}

impl LanHost {
    async fn open() -> Result<(u16, Self), String> {
        let listener = match TcpListener::bind((Ipv4Addr::UNSPECIFIED, DEFAULT_PORT)).await {
            Ok(l) => l,
            Err(_) => TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await.map_err(|e| format!("Could not open a room on this network ({e})"))?,
        };
        let port = listener.local_addr().map_err(|e| format!("Could not open a room on this network ({e})"))?.port();
        // guests of a direct jam all come from 127.0.0.1 (through this app's QUIC and tunnels)
        let limits = Limits { max_per_ip: Limits::default().max_members, ..Limits::default() };
        let relay = Relay::new(limits);
        let relay = tokio::spawn(async move { relay.serve(listener).await });
        let rooms = lan::Rooms::default();
        let answer = lan::answer(rooms.clone(), port).await;
        Ok((port, Self { rooms, relay, answer }))
    }

    fn add(&self, room: RoomId) {
        let mut rooms = self.rooms.lock().unwrap_or_else(PoisonError::into_inner);
        rooms.push(room);
        while rooms.len() > LAN_ROOMS {
            rooms.remove(0);
        }
    }
}

impl Drop for LanHost {
    fn drop(&mut self) {
        self.relay.abort();
        if let Some(a) = &self.answer {
            a.abort();
        }
    }
}

// ------------------------------------------------------------------ session

/// Something the relay said, in the order it said it.
enum Event {
    Joined { seq: u64, member: u32 },
    Left { seq: u64, member: u32 },
    Op { seq: u64, from: u32, sender: SenderId, op: Op },
}

impl Event {
    fn seq(&self) -> u64 {
        match self {
            Self::Joined { seq, .. } | Self::Left { seq, .. } | Self::Op { seq, .. } => *seq,
        }
    }
}

/// What handling a message left to do (it needs the connection).
enum Todo {
    Snapshot(SenderId),
    Rekey(Code),
    Kicked,
    Hello,
    /// The creator moved the room (direct on or off): connect anew.
    Move,
}

struct Lost {
    since: Instant,
    attempt: usize,
    next: Instant,
}

struct Session<'a> {
    out: &'a Out,
    me: SenderId,
    identity: Identity,
    name: String,
    output_ms: u32,
    offset_ms: i32,
    target: Target,
    lan: bool,
    host: Option<LanHost>,
    /// The jam server, if there is one (`host:port`).
    server: Option<(String, u16)>,
    /// This app holds the room on the server: it lives here (a direct jam).
    direct: Option<HostLink>,
    allowed: Allowed,
    /// A host given up (direct turned off), kept a moment so that what was said reaches everyone.
    retiring_host: Option<(LanHost, Instant)>,
    way: Way,
    /// This app opened the room.
    opened: bool,
    code: Code,
    sealer: Sealer,
    opener: Opener,
    room: Room,
    /// The room copy is complete (this app opened it, or the snapshot came).
    synced: bool,
    buffered: VecDeque<Event>,
    hello_at: Instant,
    clock: Clock,
    /// When members left, in room time.
    left_at: HashMap<SenderId, u64>,
    conn: Option<Conn>,
    retired: Vec<(Conn, Instant)>,
    lost: Option<Lost>,
    /// Own messages sent on this connection and come back.
    sent: u64,
    echoed: u64,
    echo_since: Instant,
    pings: u32,
    last_ping: Instant,
    latency_sent: Option<(u32, Instant)>,
    changed: bool,
    todo: Vec<Todo>,
}

impl<'a> Session<'a> {
    async fn open(start: Start, out: &'a Out) -> Result<Self, String> {
        let me = random_sender()?;
        let identity = Identity::random().map_err(|e| format!("Could not start the jam ({e})"))?;
        let opened = start.code.is_none();
        let server = match &start.place {
            Where::Server(text) => Some(host_port(text)),
            Where::Lan => None,
        };
        let mut settings = start.settings;
        settings.direct &= opened && server.is_some();
        let fresh = || Code::random().map_err(|e| format!("Could not start the jam ({e})"));
        let mut code = match start.code {
            Some(c) => c,
            None => fresh()?,
        };
        let mut direct = None;
        let mut allowed = Allowed::default();
        let (target, host, lan) = match (&server, &start.place, opened) {
            (Some(server), _, true) if settings.direct => {
                let (port, host) = LanHost::open().await?;
                allowed = Arc::new(Mutex::new(vec![code.room_id()]));
                match HostLink::open(server, code.room_id(), port, allowed.clone(), Limits::default().max_members).await {
                    Ok(link) => {
                        direct = Some(link);
                        (Target::Addr(SocketAddr::from((Ipv4Addr::LOCALHOST, port))), Some(host), false)
                    }
                    Err(HostError::Unsupported) => {
                        out.send(JamEv::DirectUnsupported);
                        settings.direct = false;
                        (Target::Host(server.0.clone(), server.1), None, false)
                    }
                    Err(HostError::Failed(e)) => return Err(e),
                }
            }
            (Some(server), _, _) => (Target::Host(server.0.clone(), server.1), None, false),
            (None, _, true) => {
                let (port, host) = LanHost::open().await?;
                (Target::Addr(SocketAddr::from((Ipv4Addr::LOCALHOST, port))), Some(host), true)
            }
            (None, _, false) => match lan::find(code.room_id()).await {
                Some(a) => (Target::Addr(a), None, true),
                None => return Err("No jam with this code found on this network".into()),
            },
        };
        let clock = Clock::new();
        let mut way = Way::new();
        let mut tries = 0;
        let (conn, welcome) = loop {
            if let Some(h) = &host {
                h.add(code.room_id());
            }
            match join(&target, code.room_id(), opened, &clock, &mut way).await {
                Ok(c) => break c,
                Err(Refused::Said(ErrorKind::RoomExists)) if opened && tries < 3 => {
                    tries += 1;
                    code = fresh()?;
                }
                Err(r) => return Err(refusal(&r)),
            }
        };
        let now = Instant::now();
        let mut s = Self {
            out,
            me,
            identity,
            name: start.name,
            output_ms: start.output_latency_ms,
            offset_ms: start.offset_ms,
            target,
            lan,
            host,
            server,
            direct,
            allowed,
            retiring_host: None,
            way,
            opened,
            sealer: Sealer::new(&code, 0, me),
            opener: Opener::new(&code, 0),
            code,
            room: Room::new(),
            synced: false,
            buffered: VecDeque::new(),
            hello_at: now,
            clock,
            left_at: HashMap::new(),
            conn: None,
            retired: Vec::new(),
            lost: None,
            sent: 0,
            echoed: 0,
            echo_since: now,
            pings: 0,
            last_ping: now,
            latency_sent: None,
            changed: false,
            todo: Vec::new(),
        };
        out.send(JamEv::Opened { code: s.code.clone(), lan, me });
        s.connected(conn, &welcome, opened).await;
        if opened && settings != Settings::default() {
            s.send_op(&Op::Settings(settings)).await;
        }
        Ok(s)
    }

    async fn serve(&mut self, cmds: &mut mpsc::Receiver<JamCmd>) {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let go = tokio::select! {
                cmd = cmds.recv() => match cmd {
                    None | Some(JamCmd::Leave) => false,
                    Some(cmd) => {
                        self.command(cmd).await;
                        true
                    }
                },
                msg = next_frame(&mut self.conn) => {
                    match msg {
                        Some(msg) => {
                            self.handle(msg);
                            // whatever else is there, before the room goes out
                            for _ in 0..64 {
                                let Some(msg) = self.conn.as_mut().and_then(|c| c.frames.try_recv().ok()) else { break };
                                self.handle(msg);
                            }
                        }
                        None => self.lose(),
                    }
                    true
                },
                _ = tick.tick() => self.tick().await,
            };
            if !go || !self.work().await {
                break;
            }
            if self.changed && self.synced {
                self.changed = false;
                self.out.room(&self.room, self.clock.view());
            }
        }
        if let Some(mut c) = self.conn.take() {
            let _ = c.writer.shutdown().await;
        }
        // (before the runtime goes: QUIC says goodbye in packets of its own)
        if let Some(link) = self.direct.take() {
            link.close().await;
        }
        if let Some(link) = self.way.link.take() {
            link.close().await;
        }
    }

    fn room_now(&self) -> u64 {
        self.clock.room_now(Instant::now()).unwrap_or(0)
    }

    /// The delay from the relay to this app's speakers, as the others plan with it.
    fn latency(&self) -> u32 {
        let ms = i64::from(self.clock.one_way_ms().unwrap_or(0)) + i64::from(self.output_ms) + i64::from(self.offset_ms);
        u32::try_from(ms.max(0)).unwrap_or(u32::MAX)
    }

    async fn command(&mut self, cmd: JamCmd) {
        match cmd {
            JamCmd::Op(op) => {
                if self.conn.is_some() {
                    self.send_op(&op).await;
                } else {
                    log::debug!("jam: away, so this was not said");
                }
            }
            JamCmd::Latency { output_ms, offset_ms } => {
                self.output_ms = output_ms;
                self.offset_ms = offset_ms;
            }
            JamCmd::Kick(sender) => self.kick(sender).await,
            JamCmd::Settings(settings) => self.set(settings).await,
            JamCmd::Leave => {}
            #[cfg(test)]
            JamCmd::DropConnection => self.lose(),
        }
    }

    async fn send_op(&mut self, op: &Op) {
        let Some(conn) = &mut self.conn else { return };
        if self.sent == self.echoed {
            self.echo_since = Instant::now();
        }
        if write_op(conn, &mut self.sealer, op).await {
            self.sent += 1;
        } else {
            self.lose();
        }
    }

    async fn say_hello(&mut self) {
        self.hello_at = Instant::now();
        let latency_ms = self.latency();
        self.latency_sent = Some((latency_ms, Instant::now()));
        let op = Op::Hello { name: self.name.clone(), public: self.identity.public, latency_ms, creator: self.opened };
        self.send_op(&op).await;
    }

    /// A new connection to the room. `mine`: this app's copy of the room is worth keeping if
    /// nobody else is there (it opened the room, or it was in it before).
    async fn connected(&mut self, conn: Conn, w: &Welcome, mine: bool) {
        let offset = i128::from(w.server_time) - i128::midpoint(i128::from(w.sent), i128::from(w.received));
        let jumped = self.clock.offset().is_some_and(|old| (offset - i128::from(old)).unsigned_abs() > CLOCK_JUMP_US);
        if jumped {
            log::info!("jam: the relay's clock started anew");
            let old_now = self.room_now();
            self.clock.forget();
            self.clock.sample(w.sent, w.server_time, w.received);
            let new_now = self.room_now();
            retime(&mut self.room, old_now, new_now);
        } else {
            self.clock.sample(w.sent, w.server_time, w.received);
        }
        self.conn = Some(conn);
        self.lost = None;
        if !self.way.told_yet || self.way.told != self.way.path {
            self.way.told_yet = true;
            self.way.told = self.way.path;
            log::debug!("jam: reached {}", self.way.path.map_or("through the server", |p| match p {
                Path::Direct => "directly",
                Path::Tunnel => "through the tunnel",
                Path::Lan => "on the local network",
            }));
            self.out.send(JamEv::Path(self.way.path));
        }
        self.sent = 0;
        self.echoed = 0;
        self.pings = 0;
        self.last_ping = Instant::now().checked_sub(PING).unwrap_or_else(Instant::now);
        self.buffered.clear();
        let alone = w.members.iter().all(|m| *m == w.member);
        self.synced = mine && alone;
        if self.synced {
            // a room of its own: the others come back by saying hello
            let now = self.room_now();
            for m in &mut self.room.members {
                if m.server_no.take().is_some() && m.sender != self.me {
                    self.left_at.insert(m.sender, now);
                }
            }
            self.changed = true;
        }
        self.say_hello().await;
    }

    /// The connection is gone: try again in a moment.
    fn lose(&mut self) {
        self.conn = None;
        if self.lost.is_none() {
            let now = Instant::now();
            self.lost = Some(Lost { since: now, attempt: 0, next: now + Duration::from_millis(RETRY_MS[0]) });
            self.out.send(JamEv::Reconnecting);
        }
    }

    /// Writes the end of a connection that is no longer used, and reads on a moment.
    async fn retire(&mut self, conn: Option<Conn>) {
        if let Some(mut c) = conn {
            let _ = c.writer.shutdown().await;
            self.retired.push((c, Instant::now()));
        }
    }

    /// Uses `code` from now on, one key generation on.
    fn use_code(&mut self, code: Code) {
        self.room.epoch += 1;
        self.sealer = Sealer::new(&code, self.room.epoch, self.me);
        self.opener = Opener::new(&code, self.room.epoch);
        self.code = code;
    }

    fn the_host(&self) -> bool {
        self.host.is_some() || (!self.lan && self.room.creator == Some(self.me))
    }

    async fn retry(&mut self) -> bool {
        let Some(lost) = &self.lost else { return true };
        let now = Instant::now();
        if now < lost.next {
            return true;
        }
        // the jam lives with its host: when that is gone, so is the jam
        let lan_guest = self.host.is_none() && (self.lan || (self.room.settings.direct && self.room.creator != Some(self.me)));
        if now.duration_since(lost.since) >= if lan_guest { LAN_GIVE_UP } else { GIVE_UP } {
            self.out.clear();
            self.out.send(JamEv::Ended(if lan_guest { "The jam has ended" } else { "Lost the connection to the jam" }.into()));
            return false;
        }
        let room = self.code.room_id();
        let mut result = join(&self.target, room, false, &self.clock, &mut self.way).await;
        if self.the_host() && matches!(result, Err(Refused::Said(ErrorKind::NoSuchRoom))) {
            // the room went with its last member: open it again
            result = join(&self.target, room, true, &self.clock, &mut self.way).await;
        }
        match result {
            Ok((conn, w)) => self.connected(conn, &w, true).await,
            Err(r) => {
                log::info!("jam: still away ({})", refusal(&r));
                if let Some(l) = &mut self.lost {
                    l.attempt += 1;
                    l.next = Instant::now() + RETRY_MS.get(l.attempt).map_or(RETRY_LATER, |ms| Duration::from_millis(*ms));
                }
            }
        }
        true
    }

    async fn tick(&mut self) -> bool {
        let now = Instant::now();
        self.retired.retain(|(_, at)| now < *at + LINGER);
        if self.retiring_host.as_ref().is_some_and(|(_, at)| now >= *at + LINGER) {
            self.retiring_host = None;
        }
        if self.conn.is_none() {
            return self.retry().await;
        }
        let every = if self.pings < FAST_PINGS { FAST_PING } else { PING };
        if now >= self.last_ping + every {
            self.pings += 1;
            self.last_ping = now;
            let ping = ToServer::Ping { client_time: self.clock.local_us(now) }.encode();
            if let Some(c) = &mut self.conn {
                if write_frame(&mut c.writer, &ping).await.is_err() {
                    self.lose();
                    return true;
                }
            }
        }
        if !self.synced {
            if now >= self.hello_at + SNAPSHOT_WAIT {
                // nobody sent the room: if it is up to this app, it goes on with what it has
                for ev in std::mem::take(&mut self.buffered) {
                    self.apply(ev);
                }
                if self.room.coordinator() == Some(self.me) {
                    log::info!("jam: no snapshot came, going on with this room");
                    self.synced = true;
                    self.changed = true;
                } else {
                    self.say_hello().await;
                }
            }
            return true;
        }
        let ms = self.latency();
        if self.latency_sent.is_none_or(|(sent, at)| sent.abs_diff(ms) > LATENCY_STEP_MS && now >= at + LATENCY_EVERY) {
            self.latency_sent = Some((ms, now));
            self.send_op(&Op::Latency { ms }).await;
        }
        if self.sent > self.echoed {
            if now < self.echo_since + ECHO_WAIT {
                return true;
            }
            self.echoed = self.sent;
        }
        for op in self.room.due(self.me, self.room_now(), self.room.lead_us(), &self.left_at) {
            self.send_op(&op).await;
        }
        true
    }

    fn handle(&mut self, msg: ToClient) {
        match msg {
            ToClient::Pong { client_time, server_time } => {
                self.clock.sample(client_time, server_time, self.clock.local_us(Instant::now()));
                self.changed = true;
            }
            ToClient::Joined { seq, member } => self.event(Event::Joined { seq, member }),
            ToClient::Left { seq, member } => self.event(Event::Left { seq, member }),
            ToClient::Deliver { seq, from, data } => {
                let Some((sender, plain)) = self.opener.open(&data) else {
                    log::debug!("jam: a message that does not open");
                    return;
                };
                if sender == self.me && self.conn.as_ref().is_some_and(|c| c.member == from) {
                    self.echoed += 1;
                }
                let Some(op) = decode(&plain) else {
                    log::debug!("jam: a message that does not read");
                    return;
                };
                self.event(Event::Op { seq, from, sender, op });
            }
            ToClient::Error(kind) => log::warn!("jam: the relay says {kind:?}"),
            // only in a hello's answer, or to hosts and guests of a direct jam
            ToClient::Welcome { .. }
            | ToClient::Hosting { .. }
            | ToClient::Hosted { .. }
            | ToClient::Seen { .. }
            | ToClient::Peer { .. }
            | ToClient::Incoming { .. }
            | ToClient::Dial { .. } => {}
        }
    }

    fn event(&mut self, ev: Event) {
        if self.synced {
            self.apply(ev);
            return;
        }
        match ev {
            Event::Op { op: Op::Snapshot { for_sender, upto_seq, room }, .. } => {
                if for_sender == self.me {
                    self.adopt(upto_seq, *room);
                }
            }
            ev => {
                if self.buffered.len() >= MAX_BUFFERED {
                    log::warn!("jam: too much happened before the snapshot came, asking again");
                    self.buffered.clear();
                    self.todo.push(Todo::Hello);
                }
                self.buffered.push_back(ev);
            }
        }
    }

    fn adopt(&mut self, upto: u64, room: Room) {
        self.room = room;
        self.synced = true;
        self.changed = true;
        let now = self.room_now();
        for m in &self.room.members {
            if m.server_no.is_none() {
                self.left_at.entry(m.sender).or_insert(now);
            }
        }
        for ev in std::mem::take(&mut self.buffered) {
            if ev.seq() > upto {
                self.apply(ev);
            }
        }
    }

    fn apply(&mut self, ev: Event) {
        let now = self.room_now();
        self.changed = true;
        let (seq, from, sender, op) = match ev {
            Event::Joined { seq, member } => return self.room.joined(seq, member),
            Event::Left { seq, member } => {
                if let Some(m) = self.room.members.iter().find(|m| m.server_no == Some(member)) {
                    self.left_at.insert(m.sender, now);
                }
                return self.room.left(seq, member);
            }
            Event::Op { seq, from, sender, op } => (seq, from, sender, op),
        };
        let from_creator = self.room.creator == Some(sender) && self.room.member(sender).is_some_and(|m| m.server_no == Some(from));
        match op {
            Op::Hello { .. } => {
                // the coordinator before the newcomer counts: a creator coming back has no room yet
                let coordinator = self.room.coordinator();
                self.room.apply(seq, from, sender, op, now);
                self.left_at.remove(&sender);
                if sender != self.me && coordinator == Some(self.me) {
                    self.todo.push(Todo::Snapshot(sender));
                }
            }
            Op::Kicked { sender: gone } if from_creator && gone == self.me => self.todo.push(Todo::Kicked),
            Op::Rekey { sealed } if from_creator && sender != self.me => {
                let public = self.room.member(sender).map(|m| m.public);
                // none for this member: it is the one removed (it was told so just before)
                let Some(mine) = sealed.iter().find(|(s, _)| *s == self.me) else { return };
                let code = Some(mine)
                    .zip(public)
                    .and_then(|((_, data), public)| self.identity.open_from(&public, data))
                    .and_then(|b| <[u8; 10]>::try_from(b.as_slice()).ok())
                    .map(Code::from_bytes);
                match code {
                    Some(code) => self.todo.push(Todo::Rekey(code)),
                    None => log::warn!("jam: the new code did not open"),
                }
            }
            op => {
                if let Op::Forget { sender: gone } | Op::Kicked { sender: gone } = &op {
                    self.left_at.remove(gone);
                }
                let moves = matches!(&op, Op::Settings(new) if from_creator && sender != self.me && new.direct != self.room.settings.direct);
                self.room.apply(seq, from, sender, op, now);
                if moves {
                    self.todo.push(Todo::Move);
                }
            }
        }
    }

    /// What handling messages left to do; `false` when the session is over.
    async fn work(&mut self) -> bool {
        for todo in std::mem::take(&mut self.todo) {
            match todo {
                Todo::Snapshot(to) => {
                    let op = Op::Snapshot { for_sender: to, upto_seq: self.room.last_seq, room: Box::new(self.room.clone()) };
                    self.send_op(&op).await;
                }
                Todo::Rekey(code) => self.rekeyed(code).await,
                Todo::Hello => self.say_hello().await,
                Todo::Move => {
                    let old = self.conn.take();
                    self.retire(old).await;
                    self.way.link = None;
                    self.lose();
                    if let Some(l) = &mut self.lost {
                        l.next = Instant::now();
                    }
                }
                Todo::Kicked => {
                    self.out.clear();
                    self.out.send(JamEv::Kicked);
                    return false;
                }
            }
        }
        true
    }

    /// Someone was removed: the creator sent this app the room's new code.
    async fn rekeyed(&mut self, code: Code) {
        self.use_code(code.clone());
        let old = self.conn.take();
        self.retire(old).await;
        if let Some(h) = &self.host {
            h.add(code.room_id());
        }
        self.out.send(JamEv::NewCode(code));
        match join(&self.target, self.code.room_id(), false, &self.clock, &mut self.way).await {
            Ok((conn, w)) => self.connected(conn, &w, true).await,
            Err(r) => {
                log::info!("jam: could not follow to the new room yet ({})", refusal(&r));
                self.lose();
            }
        }
    }

    /// Removes `victim`: a new room with a new code, which everyone else is sent sealed to them.
    async fn kick(&mut self, victim: SenderId) {
        if self.room.creator != Some(self.me) || victim == self.me || !self.synced || self.conn.is_none() {
            return;
        }
        let mut tries = 0;
        let (code, conn, welcome) = loop {
            let Ok(code) = Code::random() else { return };
            if let Some(h) = &self.host {
                h.add(code.room_id());
            }
            match join(&self.target, code.room_id(), true, &self.clock, &mut self.way).await {
                Ok((conn, w)) => break (code, conn, w),
                Err(Refused::Said(ErrorKind::RoomExists)) if tries < 3 => tries += 1,
                Err(r) => {
                    log::warn!("jam: no new room for the others ({})", refusal(&r));
                    return;
                }
            }
        };
        let old_room = self.code.room_id();
        if let Some(link) = &mut self.direct {
            // guests follow through the server: it must know the new room lives here
            allow(&self.allowed, code.room_id());
            match link.hold(code.room_id()).await {
                Ok(()) => {}
                Err(HostError::Failed(e)) => {
                    log::warn!("jam: no new room for the others ({e})");
                    return;
                }
                Err(HostError::Unsupported) => {
                    log::warn!("jam: no new room for the others (the server forgot direct jams)");
                    return;
                }
            }
        }
        let bytes = code.to_bytes();
        let sealed: Vec<(SenderId, Vec<u8>)> = self
            .room
            .members
            .iter()
            .filter(|m| m.sender != self.me && m.sender != victim && m.server_no.is_some())
            .filter_map(|m| Some((m.sender, self.identity.seal_to(&m.public, &bytes).ok()?)))
            .collect();
        // into the new room first, so that whoever follows finds this app there
        let mut old_conn = self.conn.take();
        let mut old_sealer = Sealer::new(&self.code, self.room.epoch, self.me);
        std::mem::swap(&mut old_sealer, &mut self.sealer);
        self.room.forget(victim);
        self.left_at.remove(&victim);
        self.use_code(code.clone());
        self.connected(conn, &welcome, true).await;
        if let Some(c) = &mut old_conn {
            let _ = write_op(c, &mut old_sealer, &Op::Kicked { sender: victim }).await && write_op(c, &mut old_sealer, &Op::Rekey { sealed }).await;
        }
        self.retire(old_conn).await;
        if let Some(link) = &mut self.direct {
            // the old code leads nowhere now
            link.release(old_room);
            self.allowed.lock().unwrap_or_else(PoisonError::into_inner).retain(|r| *r != old_room);
        }
        self.out.send(JamEv::NewCode(code));
    }

    /// The creator changes how the jam is reached; a change of `direct` moves the room.
    async fn set(&mut self, mut new: Settings) {
        if self.room.creator != Some(self.me) || !self.synced || self.conn.is_none() {
            return;
        }
        new.direct &= self.server.is_some();
        if new == self.room.settings {
            return;
        }
        let moved = match (self.room.settings.direct, new.direct) {
            (false, true) => self.go_direct(new).await,
            (true, false) => self.leave_direct(new).await,
            _ => false,
        };
        if !moved {
            new.direct = self.room.settings.direct;
            if new != self.room.settings {
                self.send_op(&Op::Settings(new)).await;
            }
        }
    }

    /// Moves the room to this app: its relay, held on the server. Tells the others in the old
    /// room once the new one is there.
    async fn go_direct(&mut self, new: Settings) -> bool {
        let Some(server) = self.server.clone() else { return false };
        let room = self.code.room_id();
        let (port, host) = match LanHost::open().await {
            Ok(h) => h,
            Err(e) => {
                log::info!("jam: could not go direct ({e})");
                return false;
            }
        };
        host.add(room);
        let allowed: Allowed = Arc::new(Mutex::new(vec![room]));
        let link = match HostLink::open(&server, room, port, allowed.clone(), Limits::default().max_members).await {
            Ok(l) => l,
            Err(HostError::Unsupported) => {
                self.out.send(JamEv::DirectUnsupported);
                return false;
            }
            Err(HostError::Failed(e)) => {
                log::info!("jam: could not go direct ({e})");
                return false;
            }
        };
        let local = Target::Addr(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
        let (conn, w) = match join(&local, room, true, &self.clock, &mut self.way).await {
            Ok(c) => c,
            Err(r) => {
                log::info!("jam: could not go direct ({})", refusal(&r));
                return false;
            }
        };
        self.move_to(conn, &w, new).await;
        self.target = local;
        self.host = Some(host);
        self.direct = Some(link);
        self.allowed = allowed;
        true
    }

    /// Moves the room back to the server. Lets go of it there first, so that whoever comes back
    /// finds the room the server carries, not the one about to close here.
    async fn leave_direct(&mut self, new: Settings) -> bool {
        let Some(server) = self.server.clone() else { return false };
        let room = self.code.room_id();
        self.direct = None;
        let target = Target::Host(server.0, server.1);
        let until = Instant::now() + UNHOST_WAIT;
        let result = loop {
            match join(&target, room, true, &self.clock, &mut self.way).await {
                // (still hosted until the server noticed; or a room left over there)
                Err(Refused::Said(ErrorKind::RoomExists)) if Instant::now() < until => tokio::time::sleep(Duration::from_millis(100)).await,
                Err(Refused::Said(ErrorKind::RoomExists)) => break join(&target, room, false, &self.clock, &mut self.way).await,
                other => break other,
            }
        };
        self.target = target;
        self.retiring_host = self.host.take().map(|h| (h, Instant::now()));
        self.allowed = Allowed::default();
        match result {
            Ok((conn, w)) => self.move_to(conn, &w, new).await,
            Err(r) => {
                log::info!("jam: could not move the room back yet ({})", refusal(&r));
                let mut old = self.conn.take();
                if let Some(c) = &mut old {
                    let _ = write_op(c, &mut self.sealer, &Op::Settings(new)).await;
                }
                self.retire(old).await;
                self.lose();
            }
        }
        true
    }

    /// Says `new` in the old room, then goes on in the new one (`conn`) and says it there too.
    async fn move_to(&mut self, conn: Conn, w: &Welcome, new: Settings) {
        let mut old = self.conn.take();
        if let Some(c) = &mut old {
            let _ = write_op(c, &mut self.sealer, &Op::Settings(new)).await;
        }
        self.retire(old).await;
        self.connected(conn, w, true).await;
        self.send_op(&Op::Settings(new)).await;
    }
}

/// Lets `room` in at this app's relay (with at most one other: the old one after a kick).
fn allow(allowed: &Allowed, room: RoomId) {
    let mut rooms = allowed.lock().unwrap_or_else(PoisonError::into_inner);
    rooms.push(room);
    while rooms.len() > LAN_ROOMS {
        rooms.remove(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jam::room::{After, Play, Settings};
    use crate::model::Track;
    use jam_proto::relay::{Limits, Relay};

    /// A relay on loopback (TCP and UDP on one port), in a runtime of its own.
    fn relay() -> String {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let (l, udp) = loop {
                    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    if let Ok(udp) = tokio::net::UdpSocket::bind(l.local_addr().unwrap()).await {
                        break (l, udp);
                    }
                };
                tx.send(l.local_addr().unwrap().to_string()).unwrap();
                let relay = Relay::new(Limits::default());
                let r = relay.clone();
                tokio::spawn(async move { r.serve_udp(udp).await });
                relay.serve(l).await;
            });
        });
        rx.recv().unwrap()
    }

    /// A jam server as 1.3.0 was: it does not know `Host` and closes such a connection.
    fn old_relay() -> String {
        let real = relay();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                tx.send(l.local_addr().unwrap().to_string()).unwrap();
                while let Ok((mut c, _)) = l.accept().await {
                    let real = real.clone();
                    tokio::spawn(async move {
                        let Ok(first) = read_frame(&mut c).await else { return };
                        if matches!(ToServer::decode(&first), Some(ToServer::Host { .. }) | None) {
                            return;
                        }
                        let mut up = TcpStream::connect(real).await.unwrap();
                        write_frame(&mut up, &first).await.unwrap();
                        let _ = tokio::io::copy_bidirectional(&mut c, &mut up).await;
                    });
                }
            });
        });
        rx.recv().unwrap()
    }

    fn start(place: Where, code: Option<Code>, name: &str) -> Jam {
        start_with(place, code, name, Settings::default())
    }

    fn start_with(place: Where, code: Option<Code>, name: &str, settings: Settings) -> Jam {
        Jam::start(Start { place, code, name: name.into(), output_latency_ms: 20, offset_ms: 0, settings })
    }

    const DIRECT: Settings = Settings { direct: true, discord: false };

    /// Rooms on this computer answer on UDP 7744, and only one of them can: one test at a time.
    fn lan_port() -> std::sync::MutexGuard<'static, ()> {
        static PORT: Mutex<()> = Mutex::new(());
        PORT.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn all_here(r: &Room, n: usize) -> bool {
        r.members.len() == n && r.members.iter().all(|m| m.server_no.is_some())
    }

    fn playing(r: &Room) -> bool {
        matches!(r.play, Play::Playing { .. })
    }

    /// A playing room: two songs, the first one started for everyone.
    fn play_in(jams: &[&Jam], creator: SenderId) {
        jams[0].send(JamCmd::Op(Op::Add { entries: tracks(2), after: After::End, seed: 0 }));
        for j in jams {
            room_where(j, 5, |r| r.queue.len() == 2);
        }
        jams[0].send(JamCmd::Op(Op::PlayEntry { entry: (creator, 1), pos: 0.0, play: true }));
        let prep = prep_of(&room_where(jams[0], 5, |r| prep_of(r).is_some())).unwrap();
        for j in jams {
            j.send(JamCmd::Op(Op::Ready { prep, duration_ms: 100_000 }));
        }
        for j in jams {
            room_where(j, 5, playing);
        }
    }

    #[test]
    fn a_direct_jam_takes_two_guests() {
        let _port = lan_port();
        let addr = relay();
        let a = start_with(Where::Server(addr.clone()), None, "A", DIRECT);
        let (code, _) = opened(&a);
        let b = start(Where::Server(addr.clone()), Some(code.clone()), "B");
        let c = start(Where::Server(addr), Some(code), "C");
        opened(&b);
        opened(&c);
        let path = wait(&b, 10, |ev| if let JamEv::Path(p) = ev { Some(p) } else { None });
        assert!(path.is_some(), "B came in directly, on the local network or through the tunnel");
        let ra = room_where(&a, 10, |r| all_here(r, 3));
        assert!(ra.settings.direct);
        room_where(&c, 10, |r| all_here(r, 3) && r.settings.direct);
    }

    #[test]
    fn switching_direct_off_and_on_keeps_everyone() {
        let _port = lan_port();
        let Pair { a, b, a_me, .. } = pair();
        play_in(&[&a, &b], a_me);
        // (`wait` passes over other events: the path first, it comes before the room)
        a.send(JamCmd::Settings(DIRECT));
        wait(&b, 10, |ev| matches!(ev, JamEv::Path(Some(_))).then_some(()));
        room_where(&b, 10, |r| r.settings.direct && all_here(r, 2) && playing(r));
        room_where(&a, 10, |r| r.settings.direct && all_here(r, 2) && playing(r));
        a.send(JamCmd::Settings(Settings::default()));
        wait(&b, 15, |ev| matches!(ev, JamEv::Path(None)).then_some(()));
        room_where(&b, 10, |r| !r.settings.direct && all_here(r, 2) && playing(r));
        room_where(&a, 10, |r| !r.settings.direct && all_here(r, 2) && playing(r));
        // and on again, everyone along
        a.send(JamCmd::Settings(DIRECT));
        wait(&b, 10, |ev| matches!(ev, JamEv::Path(Some(_))).then_some(()));
        room_where(&b, 10, |r| r.settings.direct && all_here(r, 2) && playing(r));
    }

    #[test]
    fn a_kick_in_a_direct_jam_moves_the_others() {
        let _port = lan_port();
        let addr = relay();
        let a = start_with(Where::Server(addr.clone()), None, "A", DIRECT);
        let (code, a_me) = opened(&a);
        let b = start(Where::Server(addr.clone()), Some(code.clone()), "B");
        let c = start(Where::Server(addr), Some(code.clone()), "C");
        let (_, b_me) = opened(&b);
        let (_, c_me) = opened(&c);
        room_where(&a, 10, |r| all_here(r, 3));
        a.send(JamCmd::Kick(c_me));
        wait(&c, 10, |ev| matches!(ev, JamEv::Kicked).then_some(()));
        let new_b = wait(&b, 10, |ev| if let JamEv::NewCode(c) = ev { Some(c) } else { None });
        assert_ne!(new_b, code);
        let rb = room_where(&b, 10, |r| all_here(r, 2));
        assert!(rb.members.iter().all(|m| m.sender == a_me || m.sender == b_me));
    }

    #[test]
    fn an_old_server_carries_the_jam() {
        let _port = lan_port();
        let addr = old_relay();
        let a = start_with(Where::Server(addr.clone()), None, "A", DIRECT);
        wait(&a, 10, |ev| matches!(ev, JamEv::DirectUnsupported).then_some(()));
        let (code, _) = opened(&a);
        let b = start(Where::Server(addr), Some(code), "B");
        opened(&b);
        let rb = room_where(&b, 10, |r| all_here(r, 2));
        assert!(!rb.settings.direct);
    }

    #[test]
    fn guests_of_a_direct_jam_give_up_when_its_host_is_gone() {
        let _port = lan_port();
        let addr = relay();
        let a = start_with(Where::Server(addr.clone()), None, "A", DIRECT);
        let (code, _) = opened(&a);
        let b = start(Where::Server(addr), Some(code), "B");
        opened(&b);
        room_where(&b, 10, |r| all_here(r, 2) && r.settings.direct);
        drop(a);
        let e = wait(&b, 30, |ev| if let JamEv::Ended(e) = ev { Some(e) } else { None });
        assert_eq!(e, "The jam has ended");
    }

    /// The next event that `pick` takes, within `secs`.
    fn wait<T>(jam: &Jam, secs: u64, mut pick: impl FnMut(JamEv) -> Option<T>) -> T {
        let until = std::time::Instant::now() + Duration::from_secs(secs);
        while std::time::Instant::now() < until {
            while let Some(ev) = jam.try_recv() {
                if let Some(t) = pick(ev) {
                    return t;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("nothing came within {secs} s");
    }

    fn opened(jam: &Jam) -> (Code, SenderId) {
        wait(jam, 5, |ev| match ev {
            JamEv::Opened { code, me, .. } => Some((code, me)),
            JamEv::Failed(e) => panic!("failed: {e}"),
            _ => None,
        })
    }

    fn room_where(jam: &Jam, secs: u64, mut cond: impl FnMut(&Room) -> bool) -> Arc<Room> {
        wait(jam, secs, |ev| match ev {
            JamEv::Room { room, .. } if cond(&room) => Some(room),
            _ => None,
        })
    }

    fn tracks(n: u32) -> Vec<(u32, Track)> {
        (1..=n).map(|i| (i, Track { id: u64::from(i), duration: 100, ..Track::default() })).collect()
    }

    struct Pair {
        a: Jam,
        b: Jam,
        code: Code,
        a_me: SenderId,
        b_me: SenderId,
        addr: String,
    }

    fn pair() -> Pair {
        let addr = relay();
        let a = start(Where::Server(addr.clone()), None, "A");
        let (code, a_me) = opened(&a);
        let b = start(Where::Server(addr.clone()), Some(code.clone()), "B");
        let (_, b_me) = opened(&b);
        room_where(&a, 5, |r| r.members.len() == 2);
        room_where(&b, 5, |r| r.members.len() == 2);
        Pair { a, b, code, a_me, b_me, addr }
    }

    #[test]
    fn two_clients_see_the_same_room() {
        let Pair { a, b, a_me, .. } = pair();
        a.send(JamCmd::Op(Op::Add { entries: tracks(3), after: After::End, seed: 0 }));
        let rb = room_where(&b, 5, |r| r.queue.len() == 3);
        assert!(rb.queue.iter().all(|e| e.added_by == a_me));
        assert_eq!(rb.creator, Some(a_me));
        let ra = room_where(&a, 5, |r| r.queue.len() == 3);
        assert_eq!(serde_json::to_string(&ra.queue).unwrap(), serde_json::to_string(&rb.queue).unwrap());
    }

    fn prep_of(r: &Room) -> Option<u64> {
        match r.play {
            Play::Preparing { prep, .. } => Some(prep),
            _ => None,
        }
    }

    #[test]
    fn a_song_change_waits_for_ready_then_starts() {
        let Pair { a, b, a_me, .. } = pair();
        a.send(JamCmd::Op(Op::Add { entries: tracks(2), after: After::End, seed: 0 }));
        room_where(&b, 5, |r| r.queue.len() == 2);
        a.send(JamCmd::Op(Op::PlayEntry { entry: (a_me, 1), pos: 0.0, play: true }));
        let prep = prep_of(&room_where(&b, 5, |r| prep_of(r).is_some())).unwrap();
        a.send(JamCmd::Op(Op::Ready { prep, duration_ms: 100_000 }));
        // not yet: B is not ready
        std::thread::sleep(Duration::from_millis(300));
        assert!(!std::iter::from_fn(|| a.try_recv()).any(|ev| matches!(ev, JamEv::Room { room, .. } if matches!(room.play, Play::Playing { .. }))));
        b.send(JamCmd::Op(Op::Ready { prep, duration_ms: 100_000 }));
        let at = |r: &Room| if let Play::Playing { at, .. } = r.play { Some(at) } else { None };
        let ra = room_where(&a, 3, |r| at(r).is_some());
        let rb = room_where(&b, 3, |r| at(r).is_some());
        assert_eq!(at(&ra), at(&rb));
    }

    #[test]
    fn reconnect_keeps_sender_and_resyncs() {
        let Pair { a, b, a_me, b_me, .. } = pair();
        b.send(JamCmd::DropConnection);
        wait(&b, 5, |ev| matches!(ev, JamEv::Reconnecting).then_some(()));
        a.send(JamCmd::Op(Op::Add { entries: tracks(2), after: After::End, seed: 0 }));
        let rb = room_where(&b, 10, |r| r.queue.len() == 2 && r.members.iter().all(|m| m.server_no.is_some()));
        assert_eq!(rb.members.len(), 2);
        assert!(rb.members.iter().any(|m| m.sender == b_me));
        assert_eq!(rb.creator, Some(a_me));
        let ra = room_where(&a, 5, |r| r.members.iter().all(|m| m.server_no.is_some()));
        assert_eq!(ra.members.len(), 2, "the same member, not a new one");
    }

    #[test]
    fn coordinator_leaves_mid_prepare() {
        let Pair { a, b, a_me, b_me, .. } = pair();
        a.send(JamCmd::Op(Op::Add { entries: tracks(2), after: After::End, seed: 0 }));
        room_where(&b, 5, |r| r.queue.len() == 2);
        a.send(JamCmd::Op(Op::PlayEntry { entry: (a_me, 1), pos: 0.0, play: true }));
        let prep = prep_of(&room_where(&b, 5, |r| prep_of(r).is_some())).unwrap();
        b.send(JamCmd::Op(Op::Ready { prep, duration_ms: 100_000 }));
        drop(a);
        let rb = room_where(&b, 8, |r| matches!(r.play, Play::Playing { .. }));
        assert_eq!(rb.coordinator(), Some(b_me));
    }

    #[test]
    fn a_kicked_member_is_locked_out() {
        let Pair { a, b, code, a_me, b_me, addr } = pair();
        let c = start(Where::Server(addr), Some(code.clone()), "C");
        let (_, c_me) = opened(&c);
        room_where(&a, 5, |r| r.members.len() == 3);
        a.send(JamCmd::Op(Op::Add { entries: tracks(2), after: After::End, seed: 0 }));
        room_where(&b, 5, |r| r.queue.len() == 2);
        a.send(JamCmd::Kick(c_me));
        wait(&c, 5, |ev| matches!(ev, JamEv::Kicked).then_some(()));
        let new_a = wait(&a, 5, |ev| if let JamEv::NewCode(c) = ev { Some(c) } else { None });
        let new_b = wait(&b, 5, |ev| if let JamEv::NewCode(c) = ev { Some(c) } else { None });
        assert_eq!(new_a, new_b);
        assert_ne!(new_a, code);
        let rb = room_where(&b, 5, |r| r.members.len() == 2 && r.members.iter().all(|m| m.server_no.is_some()));
        assert!(rb.members.iter().all(|m| m.sender == a_me || m.sender == b_me));
        assert_eq!(rb.queue.len(), 2, "the queue came along");
    }

    #[test]
    fn the_old_code_leads_nowhere_after_a_kick() {
        let Pair { a, b, code, addr, .. } = pair();
        let c = start(Where::Server(addr.clone()), Some(code.clone()), "C");
        let (_, c_me) = opened(&c);
        room_where(&a, 5, |r| r.members.len() == 3);
        a.send(JamCmd::Kick(c_me));
        wait(&c, 5, |ev| matches!(ev, JamEv::Kicked).then_some(()));
        wait(&b, 5, |ev| matches!(ev, JamEv::NewCode(_)).then_some(()));
        // everyone left the old room, so it is gone
        let until = std::time::Instant::now() + Duration::from_secs(8);
        loop {
            let d = start(Where::Server(addr.clone()), Some(code.clone()), "D");
            let failed = wait(&d, 5, |ev| match ev {
                JamEv::Failed(e) => Some(Some(e)),
                JamEv::Opened { .. } => Some(None),
                _ => None,
            });
            if failed.as_deref() == Some("No room with this code on this server") {
                break;
            }
            assert!(std::time::Instant::now() < until, "the old room is still there");
            drop(d);
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    #[test]
    fn a_lone_creator_opens_the_room_again() {
        let addr = relay();
        let a = start(Where::Server(addr.clone()), None, "A");
        let (code, a_me) = opened(&a);
        a.send(JamCmd::Op(Op::Add { entries: tracks(2), after: After::End, seed: 0 }));
        room_where(&a, 5, |r| r.queue.len() == 2);
        // alone in it: the room goes with the connection
        a.send(JamCmd::DropConnection);
        wait(&a, 5, |ev| matches!(ev, JamEv::Reconnecting).then_some(()));
        room_where(&a, 10, |r| r.members.iter().all(|m| m.server_no.is_some()));
        let b = start(Where::Server(addr), Some(code), "B");
        opened(&b);
        let rb = room_where(&b, 5, |r| r.queue.len() == 2 && r.members.len() == 2);
        assert_eq!(rb.creator, Some(a_me));
    }

    #[test]
    fn server_addresses_are_read_the_way_people_write_them() {
        assert_eq!(host_port("jam.example.org"), ("jam.example.org".into(), 7743));
        assert_eq!(host_port(" jam.example.org:9000 "), ("jam.example.org".into(), 9000));
        assert_eq!(host_port("10.0.0.2"), ("10.0.0.2".into(), 7743));
        assert_eq!(host_port("10.0.0.2:80"), ("10.0.0.2".into(), 80));
        assert_eq!(host_port("::1"), ("::1".into(), 7743));
        assert_eq!(host_port("[::1]"), ("::1".into(), 7743));
        assert_eq!(host_port("[::1]:9000"), ("::1".into(), 9000));
    }

    #[test]
    fn a_full_queue_fits_in_one_frame() {
        use crate::model::{Album, Artist};
        let mut room = Room::new();
        for i in 0..crate::jam::room::MAX_QUEUE {
            let i = u32::try_from(i).unwrap();
            let artist = Artist { id: u64::from(i) * 7, name: format!("Some Artist Name {i}"), ..Artist::default() };
            let track = Track {
                id: u64::from(i) + 100_000_000,
                title: format!("A Rather Long Song Title Number {i} (Remastered 2011)"),
                duration: 200 + i % 100,
                artist: Some(artist.clone()),
                artists: Some(vec![artist.clone(), Artist { name: format!("Featured Guest {i}"), ..artist }]),
                album: Some(Album { id: u64::from(i) * 13, title: format!("An Album Called Something {i}"), cover: Some(format!("{:08x}-1234-5678-9abc-{:012x}", i * 7919, i * 104_729)), ..Album::default() }),
                audio_quality: Some("LOSSLESS".into()),
                track_number: Some(i % 20),
                explicit: Some(false),
                ..Track::default()
            };
            room.queue.push(crate::jam::room::Entry { id: ([1; 8], i), track, added_by: [1; 8], duration_ms: Some(200_000) });
        }
        let op = Op::Snapshot { for_sender: [2; 8], upto_seq: 1, room: Box::new(room) };
        let data = encode(&op).unwrap();
        // the frame's own bytes and the seal's (nonce, tag, sender, counter)
        assert!(data.len() + 1 + 24 + 16 + 16 < MAX_FRAME, "{} bytes", data.len());
        assert!(matches!(decode(&data), Some(Op::Snapshot { room, .. }) if room.queue.len() == crate::jam::room::MAX_QUEUE));
    }

    #[test]
    fn a_wrong_code_is_reported() {
        let addr = relay();
        let j = start(Where::Server(addr), Some(Code::random().unwrap()), "X");
        let e = wait(&j, 5, |ev| if let JamEv::Failed(e) = ev { Some(e) } else { None });
        assert_eq!(e, "No room with this code on this server");
    }

    #[test]
    fn an_unreachable_server_is_reported() {
        let j = start(Where::Server("127.0.0.1:1".into()), None, "X");
        let e = wait(&j, 10, |ev| if let JamEv::Failed(e) = ev { Some(e) } else { None });
        assert!(e.starts_with("Could not reach the jam server"), "{e}");
    }

    #[test]
    fn lan_discovery_finds_the_room() {
        let _port = lan_port();
        let a = start(Where::Lan, None, "A");
        let (code, _) = opened(&a);
        let b = start(Where::Lan, Some(code), "B");
        opened(&b);
        room_where(&b, 5, |r| r.members.len() == 2);
    }
}

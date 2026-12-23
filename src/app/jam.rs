//! Jams in the app: while one is on, the room decides what plays. Everything that would change
//! the queue or the playback becomes an op for the room instead; the room comes back as the queue
//! the window shows; and what the follower says is carried out on the own audio engine, through
//! the same loading path as always (stream lookup, saved songs, errors).
//!
//! Nothing of a jam is written to disk: the own queue is kept in memory and comes back afterwards.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{clock_seed, App};
use crate::audio::AudioCmd;
use crate::config::RepeatMode;
use crate::jam::clock::{ClockView, RoomClock};
use crate::jam::code::Code;
use crate::jam::follow::{Action, EngineState, Follower, START_MARGIN};
use crate::jam::direct::Path;
use crate::jam::room::{After, EntryId, Op, Play, Room, Settings, MAX_QUEUE};
use crate::jam::seal::SenderId;
use crate::jam::{Jam, JamCmd, JamEv, Start, Where};
use crate::model::Track;
use crate::transition::{Transition, TransitionMode};

/// After the audio output failed, the jam waits this long before it loads the song again.
const OUTPUT_RETRY: Duration = Duration::from_secs(3);
/// The output latency goes to the room at most this often, and only when it changed this much.
const LATENCY_EVERY: Duration = Duration::from_secs(10);
const LATENCY_STEP_MS: u32 = 10;
/// The name the others see when none is set (never the account's).
const NO_NAME: &str = "Guest";
/// The jam server is older than direct jams: the jam goes through it as before.
const DIRECT_UNSUPPORTED: &str = "This server can't connect you directly yet, so it carries the jam";

/// The own queue while a jam is on.
#[derive(Clone, Default)]
pub(super) struct SavedQueue {
    pub queue: Vec<Track>,
    pub index: usize,
    pub shuffle_order: Vec<usize>,
    pub shuffle_pos: usize,
    pub current: Option<Track>,
    pub position: f64,
    pub playing_from: Option<String>,
}

/// What someone asked for before the name was asked (see `Dialog::JamName`).
pub(super) enum JamIntent {
    Start { server: String, settings: Settings },
    Join { code: Code, server: String },
}

/// A jam being opened or joined.
pub(super) struct Pending {
    jam: Jam,
    /// This app opens the room.
    opening: bool,
    /// The code asked for (to ask again with it if joining fails).
    code: Option<Code>,
    /// The relay's address; `None` on the local network.
    server: Option<String>,
}

pub(super) struct JamState {
    pub jam: Jam,
    pub me: SenderId,
    pub code: Code,
    /// The relay's address as given; `None` on the local network.
    pub server: Option<String>,
    /// How this app reaches the jam: `None` through the server (or its own relay).
    pub path: Option<Path>,
    pub room: Arc<Room>,
    pub clock: ClockView,
    pub follower: Follower,
    pub engine: EngineState,
    pub saved: SavedQueue,
    /// Own entries added so far (their ids).
    pub counter: u32,
    pub reconnecting: bool,
    /// The first room came: until then the own playback goes on untouched.
    pub synced: bool,
    /// The entry the follower wants preloaded.
    pub preload: Option<EntryId>,
    latency_sent: Option<(u32, Instant)>,
    /// The output failed: the follower starts over after this.
    hold_until: Option<Instant>,
    /// The engine's output rate last seen (another one: the device was opened again).
    out_rate: u32,
    #[cfg(debug_assertions)]
    drift_logged: Option<Instant>,
}

/// The room's queue as the window's queue: the songs in play order, and where the current one is.
pub(super) fn mirror(room: &Room) -> (Vec<Track>, usize) {
    let tracks = room.queue.iter().map(|e| e.track.clone()).collect();
    let index = room.current().and_then(|c| room.queue.iter().position(|e| e.id == c.id)).unwrap_or(0);
    (tracks, index)
}

/// Where the room's song is now (s).
fn room_position(room: &Room, clock: &ClockView, now: Instant) -> f64 {
    match &room.play {
        Play::Playing { pos, at, .. } => {
            let Some(room_now) = clock.room_now(now) else { return *pos };
            #[allow(clippy::cast_precision_loss, reason = "µs within a song")]
            let played = room_now.saturating_sub(*at) as f64 / 1e6;
            pos + played
        }
        Play::Paused { pos, .. } | Play::Preparing { pos, .. } => *pos,
        Play::Idle => 0.0,
    }
}

/// `at` moved by the local offset (ms): positive is earlier.
fn shifted(at: Instant, offset_ms: i32, earlier: bool) -> Instant {
    let d = Duration::from_millis(u64::from(offset_ms.unsigned_abs()));
    if (offset_ms > 0) == earlier { at.checked_sub(d).unwrap_or(at) } else { at + d }
}

impl SavedQueue {
    fn of(app: &App) -> Self {
        Self {
            queue: app.queue.clone(),
            index: app.queue_index,
            shuffle_order: app.shuffle_order.clone(),
            shuffle_pos: app.shuffle_pos,
            current: app.current.clone(),
            position: app.position,
            playing_from: app.playing_from.clone(),
        }
    }

    /// What comes back: the queue with an index inside it, and where its song picks up.
    fn back(mut self) -> (Self, Option<(u64, f64)>) {
        self.index = self.index.min(self.queue.len().saturating_sub(1));
        let resume = self.current.as_ref().map(|t| (t.id, self.position));
        (self, resume)
    }

    fn restore(self, app: &mut App) {
        let (s, resume) = self.back();
        app.queue = s.queue;
        app.queue_index = s.index;
        app.shuffle_order = s.shuffle_order;
        app.shuffle_pos = s.shuffle_pos;
        app.playing_from = s.playing_from;
        app.duration = s.current.as_ref().map_or(0.0, |t| f64::from(t.duration));
        app.resume = resume;
        app.current = s.current;
        app.position = s.position;
        app.position_at = Instant::now();
    }
}

/// Where a jam happens, from a server address as people type it (empty: the local network).
pub(super) fn place_of(server: &str) -> Where {
    match server.trim() {
        "" => Where::Lan,
        s => Where::Server(s.to_string()),
    }
}

/// What the copy button puts on the clipboard.
pub(super) fn invitation(code: &Code, server: Option<&str>) -> String {
    match server {
        Some(s) => format!("Oxytide jam: {} · server {s}", code.display()),
        None => format!("Oxytide jam: {}", code.display()),
    }
}

/// What an action is, for the debug log: no song and nothing of an op.
fn summary(action: &Action) -> String {
    match action {
        Action::Load { pos, .. } => format!("load at {pos:.3} s"),
        Action::Preload { .. } => "preload".into(),
        Action::ClearPreload => "clear the preload".into(),
        Action::StartAt { pos, .. } => format!("start at {pos:.3} s"),
        Action::Pause => "pause".into(),
        Action::Seek { pos } => format!("seek to {pos:.3} s"),
        Action::Report(_) => "report".into(),
        Action::Silence => "silence".into(),
    }
}

/// The code (and server) from a pasted invitation (see `invitation`); `None` for anything else.
pub(super) fn read_invitation(text: &str) -> Option<(Code, Option<String>)> {
    let rest = text.trim().strip_prefix("Oxytide jam:")?;
    let (code, server) = match rest.split_once("· server") {
        Some((code, server)) => (code, Some(server.trim().to_string()).filter(|s| !s.is_empty())),
        None => (rest, None),
    };
    Some((Code::parse(code.trim())?, server))
}

/// Whether Discord has to hear of the jam again: it began, ended, got a new code or someone came
/// or went.
fn party_news(told: Option<&(Code, usize)>, now: Option<(&Code, usize)>) -> bool {
    told.map(|(code, people)| (code, *people)) != now
}

/// At most `max` characters of `text`.
pub(super) fn clip_chars(text: &mut String, max: usize) {
    if let Some((cut, _)) = text.char_indices().nth(max) {
        text.truncate(cut);
    }
}

impl App {
    /// Starts or joins as asked, once there is a name to go by (otherwise it asks for one).
    pub(super) fn jam_begin(&mut self, intent: JamIntent) {
        if self.cfg.jam_name.trim().is_empty() {
            self.dialog = Some(super::Dialog::JamName { name: String::new(), then: intent });
            return;
        }
        match intent {
            JamIntent::Start { server, settings } => self.jam_start(place_of(&server), None, settings),
            JamIntent::Join { code, server } => self.jam_start(place_of(&server), Some(code), Settings::default()),
        }
    }

    /// Opens a room (`code` `None`, with `settings`) or joins one; the jam is on once it says it is.
    pub(super) fn jam_start(&mut self, place: Where, code: Option<Code>, settings: Settings) {
        if self.jam.is_some() || self.jam_pending.is_some() {
            return;
        }
        let name = match self.cfg.jam_name.trim() {
            "" => NO_NAME.to_string(),
            name => name.to_string(),
        };
        let opening = code.is_none();
        let server = match &place {
            Where::Lan => None,
            Where::Server(s) => Some(s.clone()),
        };
        let jam = Jam::start(Start { place, code: code.clone(), name, output_latency_ms: self.out_latency_ms, offset_ms: self.cfg.jam_offset_ms(), settings });
        self.jam_pending = Some(Pending { jam, opening, code, server });
        self.toast(if opening { "Opening a jam…".into() } else { "Joining the jam…".into() });
    }

    pub(super) fn jam_connecting(&self) -> bool {
        self.jam_pending.is_some()
    }

    pub(super) fn in_jam(&self) -> bool {
        self.jam.is_some()
    }

    /// Leaves the jam (or stops opening one): the own queue comes back, paused where it was.
    pub(super) fn jam_leave(&mut self, notice: Option<String>) {
        self.jam_pending = None;
        let Some(state) = self.jam.take() else {
            if let Some(n) = notice {
                self.toast(n);
            }
            return;
        };
        // (dropping the session leaves the room)
        let JamState { saved, .. } = *state;
        self.audio.send(AudioCmd::Halt);
        self.audio.send(AudioCmd::SetTransition(self.cfg.transition()));
        self.loading = None;
        self.preload = None;
        self.radio_for = None;
        saved.restore(self);
        self.finished = true;
        self.playing = false;
        if let Some(n) = notice {
            self.toast(n);
        }
    }

    pub(super) fn jam_op(&self, op: Op) {
        if let Some(state) = &self.jam {
            state.jam.send(JamCmd::Op(op));
        }
    }

    /// Shuffle and repeat as they count now: the room's during a jam.
    pub(super) fn shuffle_on(&self) -> bool {
        self.jam.as_ref().map_or(self.cfg.shuffle, |j| j.room.unshuffled.is_some())
    }

    pub(super) fn repeat_mode(&self) -> RepeatMode {
        self.jam.as_ref().map_or(self.cfg.repeat, |j| j.room.repeat)
    }

    /// The room's current entry and where it is now.
    fn jam_current(&self) -> Option<(EntryId, f64)> {
        let state = self.jam.as_ref()?;
        let entry = state.room.current()?.id;
        Some((entry, room_position(&state.room, &state.clock, Instant::now())))
    }

    /// The room time `lead` from now, at least `min` ahead.
    fn jam_at(&self, min: Duration) -> u64 {
        let Some(state) = &self.jam else { return 0 };
        let lead = state.room.lead_us().max(u64::try_from(min.as_micros()).unwrap_or(0));
        state.clock.room_now(Instant::now()).unwrap_or(0) + lead
    }

    /// New entries for `tracks`, with the next own ids.
    fn jam_entries(&mut self, tracks: Vec<Track>) -> Vec<(u32, Track)> {
        let Some(state) = &mut self.jam else { return Vec::new() };
        tracks
            .into_iter()
            .map(|mut t| {
                state.counter += 1;
                // the stream address is the own account's business
                t.url = None;
                (state.counter, t)
            })
            .collect()
    }

    /// The room's free places; a toast if `wanted` does not fit.
    fn jam_room_for(&mut self, wanted: usize) -> usize {
        let free = self.jam.as_ref().map_or(0, |j| MAX_QUEUE.saturating_sub(j.room.queue.len()));
        if wanted > free {
            self.toast(if free == 0 { format!("The jam's queue is full ({MAX_QUEUE} songs)") } else { format!("Only {free} of the songs fit into the jam's queue") });
        }
        free
    }

    /// Plays `tracks` from `index` in the jam: they go in after the current song.
    pub(super) fn jam_play(&mut self, tracks: Vec<Track>, index: usize) {
        if tracks.is_empty() {
            return;
        }
        let index = index.min(tracks.len() - 1);
        let free = self.jam_room_for(tracks.len());
        if free == 0 {
            return;
        }
        // what does not fit goes, but never the song asked for
        let (tracks, index) = if tracks.len() > free { (tracks.into_iter().skip(index).take(free).collect(), 0) } else { (tracks, index) };
        let entries = self.jam_entries(tracks);
        let Some(&(first, _)) = entries.get(index) else { return };
        let me = self.jam.as_ref().map_or([0; 8], |j| j.me);
        self.jam_op(Op::Add { entries, after: After::Current, seed: clock_seed() });
        self.jam_op(Op::PlayEntry { entry: (me, first), pos: 0.0, play: true });
    }

    pub(super) fn jam_insert(&mut self, tracks: Vec<Track>, next: bool) {
        let empty = self.jam.as_ref().is_none_or(|j| j.room.queue.is_empty());
        if empty {
            self.jam_play(tracks, 0);
            return;
        }
        let free = self.jam_room_for(tracks.len());
        let tracks: Vec<Track> = tracks.into_iter().take(free).collect();
        if tracks.is_empty() {
            return;
        }
        let entries = self.jam_entries(tracks);
        self.jam_op(Op::Add { entries, after: if next { After::Current } else { After::End }, seed: clock_seed() });
    }

    /// The entry at a place of the window's queue (which is the room's).
    fn jam_entry_at(&self, idx: usize) -> Option<EntryId> {
        self.jam.as_ref()?.room.queue.get(idx).map(|e| e.id)
    }

    pub(super) fn jam_remove(&mut self, idx: usize) {
        if let Some(entry) = self.jam_entry_at(idx) {
            self.jam_op(Op::Remove { entry });
        }
    }

    pub(super) fn jam_jump(&mut self, idx: usize) {
        if let Some(entry) = self.jam_entry_at(idx) {
            self.jam_op(Op::PlayEntry { entry, pos: 0.0, play: true });
        }
    }

    pub(super) fn jam_next(&mut self) {
        if let Some((expect, _)) = self.jam_current() {
            self.jam_op(Op::Next { expect });
        }
    }

    pub(super) fn jam_previous(&mut self) {
        let Some((expect, pos)) = self.jam_current() else { return };
        if pos > 3.0 {
            self.jam_seek(0.0);
        } else {
            self.jam_op(Op::Prev { expect });
        }
    }

    pub(super) fn jam_toggle(&mut self) {
        let Some(state) = &self.jam else { return };
        let Some((expect, pos)) = self.jam_current() else {
            // nothing chosen yet: the queue from its start
            if let Some(entry) = state.room.queue.first().map(|e| e.id) {
                self.jam_op(Op::PlayEntry { entry, pos: 0.0, play: true });
            }
            return;
        };
        let playing = matches!(state.room.play, Play::Playing { .. } | Play::Preparing { play: true, .. });
        if playing {
            self.jam_op(Op::Pause { expect, pos });
        } else {
            let at = self.jam_at(Duration::ZERO);
            self.jam_op(Op::Resume { expect, pos, at });
        }
    }

    pub(super) fn jam_seek(&mut self, pos: f64) {
        let Some((expect, _)) = self.jam_current() else { return };
        // a seek rebuilds the engine's deck: give it the time for that, and the op its way there
        let at = self.jam_at(START_MARGIN + Duration::from_millis(100));
        self.position = pos;
        self.position_at = Instant::now();
        self.jam_op(Op::Seek { expect, pos, at });
    }

    pub(super) fn jam_shuffle(&mut self) {
        let on = !self.shuffle_on();
        self.jam_op(Op::SetShuffle { on, seed: clock_seed() });
    }

    pub(super) fn jam_repeat(&mut self, mode: RepeatMode) {
        self.jam_op(Op::SetRepeat(mode));
    }

    /// Autoplay in a jam: the coordinator asks for the radio of the last song.
    pub(super) fn jam_keep_going(&mut self) {
        let Some(state) = &self.jam else { return };
        if !self.cfg.autoplay_radio || self.offline || state.room.repeat != RepeatMode::Off || state.room.coordinator() != Some(state.me) {
            return;
        }
        let Some(entry) = state.room.current() else { return };
        if !matches!(state.room.play, Play::Playing { .. }) || state.room.next_after(entry.id).is_some() {
            return;
        }
        let id = entry.track.id;
        if self.radio_for == Some(id) {
            return;
        }
        log::debug!("jam autoplay: the queue ends with {id}, asking for similar songs");
        self.radio_for = Some(id);
        self.net.send(crate::net::Cmd::Radio { track_id: id });
    }

    /// The radio's songs for the jam: the ones not in its queue yet, at its end.
    pub(super) fn jam_radio(&mut self, tracks: Vec<Track>) {
        let Some(state) = &self.jam else { return };
        let known: std::collections::HashSet<u64> = state.room.queue.iter().map(|e| e.track.id).collect();
        let fresh: Vec<Track> = tracks.into_iter().filter(|t| !known.contains(&t.id)).collect();
        if !fresh.is_empty() {
            self.jam_insert(fresh, false);
        }
    }

    /// What the follower wants preloaded, as `refresh_preload` keeps it: (queue index, -, id).
    pub(super) fn jam_preload_want(&self) -> Option<(usize, Option<usize>, u64)> {
        let state = self.jam.as_ref()?;
        let want = state.preload?;
        let idx = state.room.queue.iter().position(|e| e.id == want)?;
        let id = state.room.queue[idx].track.id;
        // the engine went on to it already, and the room has not said so yet
        if state.engine.track_id == Some(id) {
            return None;
        }
        Some((idx, None, id))
    }

    /// Debug builds only: `OXYTIDE_JAM=lan` or `OXYTIDE_JAM=host:port` opens a jam a few seconds
    /// after the start (`OXYTIDE_JAM_AT=<s>`, default 4) and writes its code to the file
    /// `OXYTIDE_JAM_CODE_OUT`; with `OXYTIDE_JAM_CODE_IN=<file>` it joins the jam whose code is
    /// in that file instead (once the file is there). `OXYTIDE_JAM_SCRIPT=10:pause;14:play;
    /// 18:seek=5;22:next;30:prev;35:kick=Bo;38:direct=off;40:leave` presses buttons that many seconds
    /// after the start. `OXYTIDE_JAM_DIRECT` opens a direct jam.
    /// For trying jams with several instances.
    #[cfg(debug_assertions)]
    pub(super) fn jam_hook(&mut self) {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::OnceLock;
        static SINCE: OnceLock<Instant> = OnceLock::new();
        static DONE: AtomicBool = AtomicBool::new(false);
        static STEP: AtomicUsize = AtomicUsize::new(0);
        let Ok(place) = std::env::var("OXYTIDE_JAM") else { return };
        let since = *SINCE.get_or_init(Instant::now);
        if DONE.load(Ordering::Relaxed) {
            let script = std::env::var("OXYTIDE_JAM_SCRIPT").unwrap_or_default();
            let steps: Vec<(f64, &str)> = script.split(';').filter_map(|s| s.split_once(':')).filter_map(|(t, a)| Some((t.trim().parse().ok()?, a.trim()))).collect();
            let n = STEP.load(Ordering::Relaxed);
            if let Some((at, act)) = steps.get(n).copied().filter(|(at, _)| since.elapsed().as_secs_f64() >= *at) {
                STEP.store(n + 1, Ordering::Relaxed);
                // (only what is done: a name or code after `=` stays out of the log)
                log::debug!("jam script at {at} s: {}", act.split('=').next().unwrap_or_default());
                match act.split_once('=') {
                    Some(("seek", pos)) => self.seek(pos.parse().unwrap_or(0.0)),
                    Some(("direct", on)) => {
                        if let Some(state) = &self.jam {
                            state.jam.send(JamCmd::Settings(Settings { direct: on == "on", ..state.room.settings }));
                        }
                    }
                    Some(("kick", name)) => {
                        if let Some(state) = &self.jam {
                            if let Some(m) = state.room.members.iter().find(|m| m.name == name && m.left_seq.is_none()) {
                                state.jam.send(JamCmd::Kick(m.sender));
                            }
                        }
                    }
                    _ => match act {
                        "pause" | "play" => self.toggle_play(),
                        "next" => self.advance(false),
                        "prev" => self.previous(),
                        "leave" => self.jam_leave(None),
                        _ => {}
                    },
                }
            }
            return;
        }
        let wait = std::env::var("OXYTIDE_JAM_AT").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(4.0);
        if since.elapsed().as_secs_f64() < wait {
            return;
        }
        let code = match std::env::var("OXYTIDE_JAM_CODE_IN") {
            Ok(path) => match std::fs::read_to_string(&path).ok().and_then(|t| Code::parse(&t)) {
                Some(code) => Some(code),
                None => return,
            },
            Err(_) => None,
        };
        DONE.store(true, Ordering::Relaxed);
        let place = if place == "lan" { Where::Lan } else { Where::Server(place) };
        // `OXYTIDE_JAM_DIRECT`: the one who opens it hosts it (a direct jam)
        let settings = Settings { direct: std::env::var_os("OXYTIDE_JAM_DIRECT").is_some(), discord: false };
        self.jam_start(place, code, settings);
    }

    // ------------------------------------------------------------ the session

    /// What the session says: the jam opened, the room changed, it is over.
    pub(super) fn handle_jam_events(&mut self) {
        if let Some(pending) = &self.jam_pending {
            let mut opened = None;
            let mut failed = None;
            let mut unsupported = false;
            while let Some(ev) = pending.jam.try_recv() {
                match ev {
                    JamEv::Opened { code, lan, me } => {
                        opened = Some((code, lan, me));
                        break;
                    }
                    JamEv::Failed(e) | JamEv::Ended(e) => {
                        failed = Some(e);
                        break;
                    }
                    JamEv::DirectUnsupported => unsupported = true,
                    _ => {}
                }
            }
            if unsupported {
                self.toast(DIRECT_UNSUPPORTED.into());
            }
            if let Some(e) = failed {
                if let Some(Pending { code: Some(code), server, .. }) = self.jam_pending.take() {
                    // ask again, with what was typed and why it did not work
                    self.dialog = Some(super::Dialog::JamJoin { code: code.display(), server: server.unwrap_or_default(), error: Some(e) });
                } else {
                    self.toast(e);
                }
                return;
            }
            if let Some((code, lan, me)) = opened {
                if let Some(p) = self.jam_pending.take() {
                    let server = if lan { None } else { p.server };
                    self.jam_opened(p.jam, code, server, me, p.opening);
                }
            }
        }
        let Some(state) = &self.jam else { return };
        // (bounded: the channel holds 256, the room one)
        let events: Vec<JamEv> = std::iter::from_fn(|| state.jam.try_recv()).take(512).collect();
        for ev in events {
            match ev {
                JamEv::Room { room, clock } => self.jam_room(room, clock),
                JamEv::Reconnecting => {
                    if let Some(s) = &mut self.jam {
                        s.reconnecting = true;
                    }
                }
                JamEv::NewCode(code) => {
                    // (the code is a secret: not in the log)
                    self.toast_secret(format!("New jam code: {}", code.display()), "The jam has a new code");
                    if let Some(s) = &mut self.jam {
                        s.code = code;
                    }
                }
                JamEv::Kicked => return self.jam_leave(Some("You were removed from the jam".into())),
                JamEv::Ended(e) | JamEv::Failed(e) => return self.jam_leave(Some(e)),
                JamEv::DirectUnsupported => self.toast(DIRECT_UNSUPPORTED.into()),
                JamEv::Path(path) => {
                    if let Some(s) = &mut self.jam {
                        s.path = path;
                    }
                }
                JamEv::Opened { .. } => {}
            }
        }
    }

    /// Shows the jam in the Discord status as a party ("(2 of 16)"), or no more once it is over.
    pub(super) fn jam_discord(&mut self) {
        let people = self.jam_people();
        let now = self.jam.as_ref().zip(people).map(|(s, n)| (&s.code, n));
        if !party_news(self.discord_party.as_ref(), now) {
            return;
        }
        let party = now.map(|(code, people)| crate::discord::JamParty { id: code.party_id(), people });
        self.discord_party = now.map(|(code, people)| (code.clone(), people));
        self.discord.send(crate::discord::DiscordCmd::Party(party));
    }

    fn jam_opened(&mut self, jam: Jam, code: Code, server: Option<String>, me: SenderId, opening: bool) {
        let saved = SavedQueue::of(self);
        // songs follow each other without a gap: a crossfade would start them apart
        self.audio.send(AudioCmd::SetTransition(Transition { mode: TransitionMode::Off, seconds: self.cfg.crossfade_secs }));
        self.radio_for = None;
        let state = JamState {
            jam,
            me,
            code,
            server,
            path: None,
            room: Arc::new(Room::new()),
            clock: ClockView::default(),
            follower: Follower::new(),
            engine: EngineState { out_latency: Duration::from_millis(u64::from(self.out_latency_ms)), ..EngineState::default() },
            saved: saved.clone(),
            counter: 0,
            reconnecting: false,
            synced: false,
            preload: None,
            latency_sent: None,
            hold_until: None,
            out_rate: 0,
            #[cfg(debug_assertions)]
            drift_logged: None,
        };
        self.jam = Some(Box::new(state));
        #[cfg(debug_assertions)]
        if let (Ok(path), Some(state)) = (std::env::var("OXYTIDE_JAM_CODE_OUT"), &self.jam) {
            let _ = crate::fsx::write_private(std::path::Path::new(&path), state.code.display().as_bytes());
        }
        if !opening || saved.queue.is_empty() {
            return;
        }
        // the one who opens the room brings the own queue along, in the order it plays
        let order: Vec<usize> = if self.shuffled() { saved.shuffle_order.clone() } else { (0..saved.queue.len()).collect() };
        let at = order.iter().position(|&i| i == saved.index).unwrap_or(0);
        let tracks: Vec<Track> = order.iter().filter_map(|&i| saved.queue.get(i).cloned()).collect();
        // what fits around the current song
        let from = at.saturating_sub(MAX_QUEUE / 10).min(tracks.len().saturating_sub(MAX_QUEUE));
        let tracks: Vec<Track> = tracks.into_iter().skip(from).take(MAX_QUEUE).collect();
        let entries = self.jam_entries(tracks);
        let Some(&(current, _)) = entries.get(at - from) else { return };
        self.jam_op(Op::Add { entries, after: After::End, seed: clock_seed() });
        if saved.current.is_some() {
            self.jam_op(Op::PlayEntry { entry: (me, current), pos: saved.position, play: self.playing });
        }
    }

    fn jam_room(&mut self, room: Arc<Room>, clock: ClockView) {
        let Some(state) = &mut self.jam else { return };
        state.room = room;
        state.clock = clock;
        state.reconnecting = false;
        state.synced = true;
        let (queue, index) = mirror(&state.room);
        let playing = matches!(state.room.play, Play::Playing { .. } | Play::Preparing { play: true, .. });
        let paused_at = match &state.room.play {
            Play::Paused { pos, .. } | Play::Preparing { pos, .. } => Some(*pos),
            Play::Playing { .. } | Play::Idle => None,
        };
        self.queue = queue;
        self.queue_index = index;
        self.shuffle_order.clear();
        self.shuffle_pos = 0;
        self.playing = playing;
        self.finished = false;
        if let Some(pos) = paused_at {
            if self.loading.is_none() {
                self.position = pos;
                self.position_at = Instant::now();
            }
        }
    }

    /// Asks the follower what to do, and does it. Every tick: readiness and drift depend on what
    /// the engine reports as much as on the room.
    pub(super) fn jam_follow(&mut self) {
        let Some(state) = &mut self.jam else { return };
        if !state.synced {
            return;
        }
        let now = Instant::now();
        if let Some(until) = state.hold_until {
            if now < until {
                return;
            }
            state.hold_until = None;
            state.follower = Follower::new();
            state.engine = EngineState { out_latency: state.engine.out_latency, ..EngineState::default() };
        }
        #[cfg(debug_assertions)]
        if state.engine.playing && state.drift_logged.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1)) {
            if let (Some((heard, at)), Some(Play::Playing { pos, at: anchor, .. })) = (state.engine.timing, Some(&state.room.play)) {
                if let Some(room_then) = state.clock.room_now(at) {
                    #[allow(clippy::cast_precision_loss, reason = "a debug line")]
                    let expected = pos + (i128::from(room_then) - i128::from(*anchor)) as f64 / 1e6;
                    // (with the moment on the system's monotonic clock: instances on one machine compare)
                    log::debug!("jam drift {:+.1} ms, heard {heard:.4} at {at:?}", (expected - heard) * 1000.0);
                    state.drift_logged = Some(now);
                }
            }
        }
        let actions = state.follower.step(&state.room, &state.clock, &state.engine, now);
        state.engine.reopened = false;
        for action in actions {
            self.jam_act(action);
        }
    }

    fn jam_act(&mut self, action: Action) {
        log::debug!("jam: {}", summary(&action));
        let offset = self.cfg.jam_offset_ms();
        match action {
            Action::Load { track, pos } => {
                let Some(state) = &mut self.jam else { return };
                state.engine = EngineState { out_latency: state.engine.out_latency, ..EngineState::default() };
                let current = state.room.current().map(|e| e.id);
                if let Some(idx) = current.and_then(|c| state.room.queue.iter().position(|e| e.id == c)).filter(|i| self.queue.get(*i).is_some_and(|t| t.id == track.id)) {
                    self.queue_index = idx;
                } else if let Some(idx) = self.queue.iter().position(|t| t.id == track.id) {
                    self.queue_index = idx;
                } else {
                    return;
                }
                self.resume = Some((track.id, pos));
                self.load_current(false);
            }
            Action::Preload { entry } => {
                if let Some(state) = &mut self.jam {
                    state.preload = Some(entry);
                }
            }
            Action::ClearPreload => {
                if let Some(state) = &mut self.jam {
                    state.preload = None;
                }
            }
            Action::StartAt { at, pos } => {
                self.audio.send(AudioCmd::StartAt { at: shifted(at, offset, true), pos });
            }
            Action::Pause => self.audio.send(AudioCmd::Pause),
            Action::Seek { pos } => {
                // the deck is built anew: what was in the buffer is gone
                if let Some(state) = &mut self.jam {
                    state.engine.buffered = 0.0;
                    state.engine.finished_buffer = false;
                }
                self.audio.send(AudioCmd::Seek(pos));
            }
            Action::Report(op) => self.jam_op(op),
            Action::Silence => {
                self.loading = None;
                self.audio.send(AudioCmd::Halt);
            }
        }
    }

    // ------------------------------------------------------- the own engine

    /// The engine started a song (`auto`: on its own, the preloaded one).
    pub(super) fn jam_started(&mut self, track_id: u64, duration: f64, playing: bool, out_rate: u32) {
        let Some(state) = &mut self.jam else { return };
        state.engine.track_id = Some(track_id);
        state.engine.duration = (duration > 0.0).then_some(duration);
        state.engine.playing = playing;
        state.engine.idle = false;
        state.engine.failed = false;
        state.engine.timing = None;
        if state.out_rate != 0 && state.out_rate != out_rate {
            state.engine.reopened = true;
        }
        state.out_rate = out_rate;
        // the play button shows the room's state, not the engine's
        self.playing = matches!(state.room.play, Play::Playing { .. } | Play::Preparing { play: true, .. });
    }

    pub(super) fn jam_paused(&mut self, paused: bool) {
        if let Some(state) = &mut self.jam {
            state.engine.playing = !paused;
            self.playing = matches!(state.room.play, Play::Playing { .. } | Play::Preparing { play: true, .. });
        }
    }

    pub(super) fn jam_ended(&mut self) {
        if let Some(state) = &mut self.jam {
            state.engine.idle = true;
            state.engine.playing = false;
        }
    }

    pub(super) fn jam_failed(&mut self) {
        if let Some(state) = &mut self.jam {
            state.engine.failed = true;
        }
    }

    pub(super) fn jam_output_failed(&mut self) {
        if let Some(state) = &mut self.jam {
            state.hold_until = Some(Instant::now() + OUTPUT_RETRY);
        }
    }

    pub(super) fn jam_buffered(&mut self, track_id: u64, secs: f64, complete: bool) {
        let loading = self.loading.is_some();
        if let Some(state) = self.jam.as_mut().filter(|s| !loading && s.engine.track_id == Some(track_id)) {
            state.engine.buffered = secs;
            state.engine.finished_buffer = complete;
        }
    }

    /// The engine says `position` is heard at `audible_at`.
    pub(super) fn jam_timing(&mut self, position: f64, audible_at: Instant) {
        let now = Instant::now();
        self.out_latency_ms = u32::try_from(audible_at.saturating_duration_since(now).as_millis()).unwrap_or(u32::MAX);
        let offset = self.cfg.jam_offset_ms();
        let loading = self.loading.is_some();
        let out_ms = self.out_latency_ms;
        let Some(state) = self.jam.as_mut() else { return };
        state.engine.out_latency = Duration::from_millis(u64::from(out_ms));
        if !loading {
            // headphones that lag play it later than the device says
            state.engine.timing = Some((position, shifted(audible_at, offset, false)));
        }
        if state.latency_sent.is_none_or(|(ms, at)| ms.abs_diff(out_ms) > LATENCY_STEP_MS && now.duration_since(at) >= LATENCY_EVERY) {
            state.latency_sent = Some((out_ms, now));
            state.jam.send(JamCmd::Latency { output_ms: out_ms, offset_ms: offset });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jam::room::Entry;

    #[test]
    fn the_log_says_what_is_done_but_not_with_what() {
        let track = Track { title: "A Very Private Song".into(), ..Track::default() };
        let load = summary(&Action::Load { track: Box::new(track), pos: 12.5 });
        assert_eq!(load, "load at 12.500 s");
        let report = summary(&Action::Report(Op::Length { entry: ([1; 8], 1), ms: 1000 }));
        assert_eq!(report, "report");
    }

    #[test]
    fn an_empty_server_means_the_local_network() {
        assert!(matches!(place_of("  "), Where::Lan));
        assert!(matches!(place_of(" jam.example.org:7743 "), Where::Server(s) if s == "jam.example.org:7743"));
    }

    #[test]
    fn a_pasted_invitation_is_read_back() {
        let code = Code::from_bytes([7; 10]);
        let (c, server) = read_invitation(&invitation(&code, Some("jam.example.org:7743"))).unwrap();
        assert_eq!((c, server.as_deref()), (code.clone(), Some("jam.example.org:7743")));
        let (c, server) = read_invitation(&format!("  {}\n", invitation(&code, None))).unwrap();
        assert_eq!((c, server), (code.clone(), None));
        assert!(read_invitation(&code.display()).is_none(), "a bare code is not an invitation");
        assert!(read_invitation("Oxytide jam: nonsense").is_none());
    }

    #[test]
    fn discord_hears_of_a_jam_only_when_it_changes() {
        let code = Code::from_bytes([7; 10]);
        assert!(!party_news(None, None));
        assert!(party_news(None, Some((&code, 1))), "a jam begins");
        assert!(!party_news(Some(&(code.clone(), 1)), Some((&code, 1))));
        assert!(party_news(Some(&(code.clone(), 1)), Some((&code, 2))), "someone came");
        assert!(party_news(Some(&(code.clone(), 2)), Some((&Code::from_bytes([8; 10]), 2))), "a new code");
        assert!(party_news(Some(&(code.clone(), 2)), None), "the jam is over");
    }

    #[test]
    fn the_invitation_says_where() {
        let code = Code::from_bytes([7; 10]);
        let shown = code.display();
        assert_eq!(invitation(&code, None), format!("Oxytide jam: {shown}"));
        assert_eq!(invitation(&code, Some("10.0.0.2:7743")), format!("Oxytide jam: {shown} · server 10.0.0.2:7743"));
    }

    #[test]
    fn names_are_cut_by_characters() {
        let mut name = "Zoë".repeat(20);
        clip_chars(&mut name, 32);
        assert_eq!(name.chars().count(), 32);
        let mut short = "Ann".to_string();
        clip_chars(&mut short, 32);
        assert_eq!(short, "Ann");
    }

    fn track(id: u64) -> Track {
        Track { id, title: format!("t{id}"), duration: 100, ..Track::default() }
    }

    #[test]
    fn a_room_queue_becomes_the_local_queue() {
        let mut room = Room::new();
        for i in 1..=3u32 {
            room.queue.push(Entry { id: ([1; 8], i), track: track(u64::from(i) * 10), added_by: [1; 8], duration_ms: None });
        }
        assert_eq!(mirror(&room).1, 0, "nothing playing: the start");
        room.play = Play::Paused { entry: ([1; 8], 3), pos: 4.0 };
        let (tracks, index) = mirror(&room);
        assert_eq!(tracks.iter().map(|t| t.id).collect::<Vec<_>>(), vec![10, 20, 30]);
        assert_eq!(index, 2);
    }

    #[test]
    fn the_saved_queue_comes_back_after_the_jam() {
        let saved = SavedQueue { queue: vec![track(1), track(2)], index: 1, shuffle_order: vec![1, 0], shuffle_pos: 1, current: Some(track(2)), position: 42.5, playing_from: Some("p".into()) };
        let (back, resume) = saved.clone().back();
        assert_eq!(back.queue.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!((back.index, back.shuffle_order, back.shuffle_pos, back.playing_from.as_deref()), (1, vec![1, 0], 1, Some("p")));
        assert_eq!(resume, Some((2, 42.5)), "paused where it was");
        // a queue that shrank cannot point past its end
        let (back, _) = SavedQueue { index: 9, ..saved }.back();
        assert_eq!(back.index, 1);
        assert_eq!(SavedQueue::default().back().1, None);
    }

    #[test]
    fn positions_follow_the_room_clock() {
        let mut room = Room::new();
        room.play = Play::Paused { entry: ([1; 8], 1), pos: 4.0 };
        let clock = ClockView::default();
        assert!((room_position(&room, &clock, Instant::now()) - 4.0).abs() < f64::EPSILON);
    }

    #[test]
    fn offsets_move_starts_earlier_and_hearing_later() {
        let now = Instant::now() + Duration::from_secs(10);
        assert_eq!(shifted(now, 100, true), now.checked_sub(Duration::from_millis(100)).unwrap());
        assert_eq!(shifted(now, 100, false), now + Duration::from_millis(100));
        assert_eq!(shifted(now, -100, true), now + Duration::from_millis(100));
        assert_eq!(shifted(now, 0, true), now);
    }
}

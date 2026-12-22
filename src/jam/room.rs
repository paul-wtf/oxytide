//! The room: members, the shared queue and what plays. Every app holds a copy and changes it only
//! by applying ops in the order the relay gave them, so all copies stay the same. Nothing here
//! reads a clock or rolls dice: times and seeds come in the ops.
//!
//! Ops about the playing song carry the entry their sender saw playing (`expect`) and are dropped
//! when that has changed: two people pressing "next" at once skip one song. Each song change
//! (`Preparing`) has its own number (`prep`, the seq of the op that began it), so a late "ready"
//! for an earlier attempt does not count.

use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use super::seal::SenderId;
use crate::config::RepeatMode;
use crate::model::Track;
use crate::nav::shuffle_with;

/// An entry in the queue: who added it and their own count.
pub type EntryId = (SenderId, u32);

pub const MAX_QUEUE: usize = 1000;
/// Members a room keeps (connected or away for a while).
pub const MAX_MEMBERS: usize = 32;
pub const PREPARE_TIMEOUT_US: u64 = 5_000_000;
pub const FORGET_AFTER_US: u64 = 120_000_000;
const MAX_NAME: usize = 32;
const MAX_LATENCY_MS: u32 = 5000;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Op {
    Hello { name: String, public: [u8; 32], latency_ms: u32, creator: bool },
    Latency { ms: u32 },
    Add { entries: Vec<(u32, Track)>, after: After, seed: u64 },
    Remove { entry: EntryId },
    Move { entry: EntryId, after: After },
    PlayEntry { entry: EntryId, pos: f64, play: bool },
    Next { expect: EntryId },
    Prev { expect: EntryId },
    Pause { expect: EntryId, pos: f64 },
    Resume { expect: EntryId, pos: f64, at: u64 },
    Seek { expect: EntryId, pos: f64, at: u64 },
    SetShuffle { on: bool, seed: u64 },
    SetRepeat(RepeatMode),
    Ready { prep: u64, duration_ms: u32 },
    /// The exact length of an entry, from the first member whose engine knows it (a song that
    /// began without a change, gaplessly, has no `Ready` to bring it).
    Length { entry: EntryId, ms: u32 },
    Unavailable { prep: u64 },
    /// From the coordinator only, like `Advanced`, `Forget` and `Snapshot`.
    Start { prep: u64, at: u64 },
    Advanced { from: EntryId, to: Option<EntryId>, at: u64 },
    Forget { sender: SenderId },
    Snapshot { for_sender: SenderId, upto_seq: u64, room: Box<Room> },
    /// From the creator only, like `Rekey` (whose content is the new code, sealed per member).
    Kicked { sender: SenderId },
    Rekey { sealed: Vec<(SenderId, Vec<u8>)> },
    /// From the creator only: how the jam is reached.
    Settings(Settings),
}

/// How a jam is reached, as its creator set it (both beta).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// The jam lives on the creator's computer; the server only introduces everyone.
    pub direct: bool,
    /// Friends can join from a member's Discord status.
    pub discord: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub enum After {
    Start,
    Current,
    End,
    Entry(EntryId),
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Member {
    pub sender: SenderId,
    /// The relay's number for its connection; `None` while it is away.
    pub server_no: Option<u32>,
    pub name: String,
    pub public: [u8; 32],
    pub latency_ms: u32,
    pub joined_seq: u64,
    pub left_seq: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Entry {
    pub id: EntryId,
    pub track: Track,
    pub added_by: SenderId,
    /// Its exact length, from the first member that loaded it.
    pub duration_ms: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum Play {
    Idle,
    Paused { entry: EntryId, pos: f64 },
    /// Everyone loads the song; it starts once all are ready (or after a while).
    Preparing { prep: u64, entry: EntryId, pos: f64, play: bool, ready: BTreeSet<SenderId>, missing: BTreeSet<SenderId>, since: u64 },
    /// `pos` seconds into the song at room time `at` (µs).
    Playing { entry: EntryId, pos: f64, at: u64 },
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Room {
    pub epoch: u32,
    pub members: Vec<Member>,
    pub creator: Option<SenderId>,
    pub queue: Vec<Entry>,
    /// The order before shuffling, while shuffle is on.
    pub unshuffled: Option<Vec<EntryId>>,
    pub repeat: RepeatMode,
    pub play: Play,
    pub last_seq: u64,
    /// (A room from an app before 1.4 has none: the defaults.)
    #[serde(default)]
    pub settings: Settings,
}

impl Default for Room {
    fn default() -> Self {
        Self::new()
    }
}

/// `pos` seconds in µs.
fn us(secs: f64) -> u64 {
    if secs.is_finite() && secs > 0.0 {
        // a song is far shorter than u64::MAX µs
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "positive and finite, checked above")]
        let v = (secs * 1e6) as u64;
        v
    } else {
        0
    }
}

impl Room {
    pub fn new() -> Self {
        Self { epoch: 0, members: Vec::new(), creator: None, queue: Vec::new(), unshuffled: None, repeat: RepeatMode::Off, play: Play::Idle, last_seq: 0, settings: Settings::default() }
    }

    pub fn member(&self, sender: SenderId) -> Option<&Member> {
        self.members.iter().find(|m| m.sender == sender)
    }

    fn index(&self, entry: EntryId) -> Option<usize> {
        self.queue.iter().position(|e| e.id == entry)
    }

    fn current_id(&self) -> Option<EntryId> {
        match &self.play {
            Play::Idle => None,
            Play::Paused { entry, .. } | Play::Preparing { entry, .. } | Play::Playing { entry, .. } => Some(*entry),
        }
    }

    pub fn current(&self) -> Option<&Entry> {
        let id = self.current_id()?;
        self.queue.iter().find(|e| e.id == id)
    }

    /// Members that are connected and said hello.
    fn present(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().filter(|m| m.server_no.is_some())
    }

    pub fn coordinator(&self) -> Option<SenderId> {
        if let Some(c) = self.creator.filter(|c| self.member(*c).is_some_and(|m| m.server_no.is_some())) {
            return Some(c);
        }
        self.present().min_by_key(|m| m.joined_seq).map(|m| m.sender)
    }

    pub fn next_after(&self, entry: EntryId) -> Option<EntryId> {
        let i = self.index(entry)?;
        match self.queue.get(i + 1) {
            Some(e) => Some(e.id),
            None if self.repeat == RepeatMode::All => self.queue.first().map(|e| e.id),
            None => None,
        }
    }

    pub fn prev_before(&self, entry: EntryId) -> Option<EntryId> {
        let i = self.index(entry)?;
        match i.checked_sub(1) {
            Some(p) => self.queue.get(p).map(|e| e.id),
            None if self.repeat == RepeatMode::All => self.queue.last().map(|e| e.id),
            None => None,
        }
    }

    /// The longest way to anyone's ears, plus a margin: how far ahead starts are planned (µs).
    /// How far ahead a start is set: the slowest output's latency, and time for the word to reach
    /// everyone through the relay and be acted on.
    pub fn lead_us(&self) -> u64 {
        let slowest = self.present().map(|m| u64::from(m.latency_ms)).max().unwrap_or(0);
        (slowest * 1000 + 250_000).min(1_000_000)
    }

    pub fn joined(&mut self, seq: u64, _server_no: u32) {
        self.last_seq = seq;
    }

    pub fn left(&mut self, seq: u64, server_no: u32) {
        self.last_seq = seq;
        if let Some(m) = self.members.iter_mut().find(|m| m.server_no == Some(server_no)) {
            m.server_no = None;
            m.left_seq = Some(seq);
        }
    }

    /// An op from `sender` (connection `from` at the relay), the `seq`th thing said in the room,
    /// at room time `now`.
    pub fn apply(&mut self, seq: u64, from: u32, sender: SenderId, op: Op, now: u64) {
        self.last_seq = seq;
        if let Op::Hello { name, public, latency_ms, creator } = op {
            self.hello(seq, from, sender, &name, public, latency_ms, creator);
            return;
        }
        if self.member(sender).is_none_or(|m| m.server_no != Some(from)) {
            return;
        }
        let coordinator = self.coordinator() == Some(sender);
        let creator = self.creator == Some(sender);
        let cur = self.current_id();
        match op {
            Op::Latency { ms } => {
                if let Some(m) = self.members.iter_mut().find(|m| m.sender == sender) {
                    m.latency_ms = ms.min(MAX_LATENCY_MS);
                }
            }
            Op::Add { entries, after, seed } => self.add(sender, entries, after, seed),
            Op::Remove { entry } => {
                if Some(entry) != cur {
                    self.queue.retain(|e| e.id != entry);
                    if let Some(u) = &mut self.unshuffled {
                        u.retain(|id| *id != entry);
                    }
                }
            }
            Op::Move { entry, after } => self.move_entry(entry, after),
            Op::PlayEntry { entry, pos, play } => self.prepare(seq, entry, pos, play, now),
            Op::Next { expect } if Some(expect) == cur => {
                if let Some(next) = self.next_after(expect) {
                    self.prepare(seq, next, 0.0, true, now);
                }
            }
            Op::Prev { expect } if Some(expect) == cur => {
                let to = self.prev_before(expect).unwrap_or(expect);
                self.prepare(seq, to, 0.0, true, now);
            }
            Op::Pause { expect, pos } if Some(expect) == cur => match &mut self.play {
                Play::Playing { entry, .. } => self.play = Play::Paused { entry: *entry, pos },
                Play::Preparing { play, .. } => *play = false,
                Play::Paused { .. } | Play::Idle => {}
            },
            Op::Resume { expect, pos, at } if Some(expect) == cur => match &mut self.play {
                Play::Paused { entry, .. } => self.play = Play::Playing { entry: *entry, pos, at },
                Play::Preparing { play, .. } => *play = true,
                Play::Playing { .. } | Play::Idle => {}
            },
            Op::Seek { expect, pos: to, at: when } if Some(expect) == cur => match &mut self.play {
                Play::Playing { pos, at, .. } => {
                    *pos = to;
                    *at = when;
                }
                Play::Paused { pos, .. } | Play::Preparing { pos, .. } => *pos = to,
                Play::Idle => {}
            },
            Op::SetShuffle { on, seed } => self.shuffle(on, seed),
            Op::SetRepeat(mode) => self.repeat = mode,
            Op::Ready { prep: p, duration_ms } => {
                if let Play::Preparing { prep, entry, ready, .. } = &mut self.play {
                    if *prep == p {
                        ready.insert(sender);
                        let entry = *entry;
                        if let Some(e) = self.queue.iter_mut().find(|e| e.id == entry) {
                            if duration_ms > 0 {
                                e.duration_ms.get_or_insert(duration_ms);
                            }
                        }
                    }
                }
            }
            Op::Length { entry, ms } => {
                if let Some(e) = self.queue.iter_mut().find(|e| e.id == entry).filter(|_| ms > 0) {
                    e.duration_ms.get_or_insert(ms);
                }
            }
            Op::Unavailable { prep: p } => {
                if let Play::Preparing { prep, missing, .. } = &mut self.play {
                    if *prep == p {
                        missing.insert(sender);
                    }
                }
            }
            Op::Start { prep: p, at } if coordinator => {
                if let Play::Preparing { prep, entry, pos, play, .. } = &self.play {
                    if *prep == p {
                        self.play = if *play { Play::Playing { entry: *entry, pos: *pos, at } } else { Play::Paused { entry: *entry, pos: *pos } };
                    }
                }
            }
            Op::Advanced { from, to, at } if coordinator => {
                if matches!(self.play, Play::Playing { entry, .. } if entry == from) {
                    self.play = match to.filter(|t| self.index(*t).is_some()) {
                        Some(to) => Play::Playing { entry: to, pos: 0.0, at },
                        // the end of the queue: stopped on the last song, like the app on its own
                        None => Play::Paused { entry: from, pos: 0.0 },
                    };
                }
            }
            Op::Forget { sender: gone } if coordinator => self.forget(gone),
            Op::Kicked { sender: gone } if creator => self.forget(gone),
            Op::Settings(settings) if creator => self.settings = settings,
            // for a song no longer playing, from someone without the right, or for the session
            Op::Next { .. } | Op::Prev { .. } | Op::Pause { .. } | Op::Resume { .. } | Op::Seek { .. } | Op::Hello { .. } | Op::Snapshot { .. } | Op::Rekey { .. } | Op::Start { .. } | Op::Advanced { .. } | Op::Forget { .. } | Op::Kicked { .. } | Op::Settings(_) => {}
        }
    }

    #[allow(clippy::too_many_arguments, reason = "the fields of a hello")]
    fn hello(&mut self, seq: u64, from: u32, sender: SenderId, name: &str, public: [u8; 32], latency_ms: u32, creator: bool) {
        let name: String = name.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
        let latency_ms = latency_ms.min(MAX_LATENCY_MS);
        // a connection number belongs to one member at a time
        for m in &mut self.members {
            if m.server_no == Some(from) && m.sender != sender {
                m.server_no = None;
            }
        }
        if let Some(m) = self.members.iter_mut().find(|m| m.sender == sender) {
            // back after a dropped connection
            m.server_no = Some(from);
            m.left_seq = None;
            m.name = name;
            m.latency_ms = latency_ms;
            return;
        }
        if self.members.len() >= MAX_MEMBERS {
            return;
        }
        self.members.push(Member { sender, server_no: Some(from), name, public, latency_ms, joined_seq: seq, left_seq: None });
        if creator && self.creator.is_none() {
            self.creator = Some(sender);
        }
    }

    pub fn forget(&mut self, gone: SenderId) {
        self.members.retain(|m| m.sender != gone);
        if self.creator == Some(gone) {
            self.creator = self.members.iter().min_by_key(|m| m.joined_seq).map(|m| m.sender);
        }
    }

    /// Where `after` puts new entries; `None` for an entry that is gone (then at the end).
    fn insert_at(&self, after: After) -> usize {
        match after {
            After::Start => 0,
            After::Current => self.current_id().and_then(|c| self.index(c)).map_or(0, |i| i + 1),
            After::End => self.queue.len(),
            After::Entry(e) => self.index(e).map_or(self.queue.len(), |i| i + 1),
        }
    }

    fn add(&mut self, sender: SenderId, entries: Vec<(u32, Track)>, after: After, seed: u64) {
        let room = MAX_QUEUE.saturating_sub(self.queue.len());
        let fresh: Vec<Entry> = entries
            .into_iter()
            .filter(|(n, _)| self.index((sender, *n)).is_none())
            .take(room)
            .map(|(n, mut track)| {
                track.url = None;
                Entry { id: (sender, n), track, added_by: sender, duration_ms: None }
            })
            .collect();
        if fresh.is_empty() {
            return;
        }
        let ids: Vec<EntryId> = fresh.iter().map(|e| e.id).collect();
        // with shuffle on, songs added at the end land at random spots among those to come
        let shuffled_end = self.unshuffled.is_some() && after == After::End;
        let cur = self.current_id();
        if let Some(u) = &mut self.unshuffled {
            let at = match after {
                After::Start => 0,
                After::End => u.len(),
                After::Current => cur.and_then(|c| u.iter().position(|x| *x == c)).map_or(0, |i| i + 1),
                After::Entry(e) => u.iter().position(|x| *x == e).map_or(u.len(), |i| i + 1),
            };
            u.splice(at..at, ids.iter().copied());
        }
        if shuffled_end {
            let first = self.current_id().and_then(|c| self.index(c)).map_or(0, |i| i + 1);
            let mut rng = seed;
            for e in fresh {
                rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                let span = self.queue.len() - first + 1;
                let at = first + usize::try_from(rng >> 33).unwrap_or(0) % span;
                self.queue.insert(at, e);
            }
        } else {
            let at = self.insert_at(after);
            self.queue.splice(at..at, fresh);
        }
    }

    fn move_entry(&mut self, entry: EntryId, after: After) {
        if after == After::Entry(entry) {
            return;
        }
        let Some(i) = self.index(entry) else { return };
        let e = self.queue.remove(i);
        let at = self.insert_at(after).min(self.queue.len());
        self.queue.insert(at, e);
    }

    fn prepare(&mut self, seq: u64, entry: EntryId, pos: f64, play: bool, now: u64) {
        if self.index(entry).is_none() {
            return;
        }
        let pos = if pos.is_finite() { pos.max(0.0) } else { 0.0 };
        self.play = Play::Preparing { prep: seq, entry, pos, play, ready: BTreeSet::new(), missing: BTreeSet::new(), since: now };
    }

    fn shuffle(&mut self, on: bool, seed: u64) {
        match (on, self.unshuffled.is_some()) {
            (true, false) => {
                self.unshuffled = Some(self.queue.iter().map(|e| e.id).collect());
                let first = self.current_id().and_then(|c| self.index(c)).map_or(0, |i| i + 1);
                // the current song goes first, the rest after it in a random order
                if let Some(c) = first.checked_sub(1) {
                    let cur = self.queue.remove(c);
                    self.queue.insert(0, cur);
                    shuffle_with(&mut self.queue[1..], seed);
                } else {
                    shuffle_with(&mut self.queue, seed);
                }
            }
            (false, true) => {
                let order = self.unshuffled.take().unwrap_or_default();
                let mut rest = std::mem::take(&mut self.queue);
                for id in order {
                    if let Some(i) = rest.iter().position(|e| e.id == id) {
                        self.queue.push(rest.remove(i));
                    }
                }
                self.queue.append(&mut rest);
            }
            _ => {}
        }
    }

    /// What the coordinator has to say now: start a prepared song, move on at a song's end, forget
    /// members away for too long. Empty for everyone else. `left_at`: when (room time) members
    /// left, as the coordinator saw it.
    pub fn due(&self, me: SenderId, now: u64, lead_us: u64, left_at: &HashMap<SenderId, u64>) -> Vec<Op> {
        if self.coordinator() != Some(me) {
            return Vec::new();
        }
        let mut out = Vec::new();
        match &self.play {
            Play::Preparing { prep, entry, play, ready, missing, since, .. } => {
                let needed: Vec<SenderId> = self.present().map(|m| m.sender).collect();
                let all_answered = needed.iter().all(|s| ready.contains(s) || missing.contains(s));
                if all_answered || now.saturating_sub(*since) >= PREPARE_TIMEOUT_US {
                    let nobody_can = !needed.is_empty() && needed.iter().all(|s| missing.contains(s));
                    match self.next_after(*entry).filter(|n| nobody_can && n != entry) {
                        Some(next) => out.push(Op::PlayEntry { entry: next, pos: 0.0, play: *play }),
                        None => out.push(Op::Start { prep: *prep, at: now + lead_us }),
                    }
                }
            }
            Play::Playing { entry, pos, at } => {
                let length = self.current().and_then(|e| e.duration_ms.or_else(|| (e.track.duration > 0).then(|| e.track.duration.saturating_mul(1000))));
                if let Some(ms) = length {
                    let end = at + (u64::from(ms) * 1000).saturating_sub(us(*pos));
                    if now >= end {
                        let to = if self.repeat == RepeatMode::One { Some(*entry) } else { self.next_after(*entry) };
                        out.push(Op::Advanced { from: *entry, to, at: end });
                    }
                }
            }
            Play::Paused { .. } | Play::Idle => {}
        }
        for m in &self.members {
            if m.server_no.is_none() && left_at.get(&m.sender).is_some_and(|t| now.saturating_sub(*t) >= FORGET_AFTER_US) {
                out.push(Op::Forget { sender: m.sender });
            }
        }
        out
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp, reason = "positions are copied around, never computed")]
mod tests {
    use super::*;

    const S: u64 = 1_000_000;

    /// A room with `n` connected members (server numbers 1..=n), the first one its creator.
    struct T {
        room: Room,
        ids: Vec<SenderId>,
        seq: u64,
        counter: u32,
    }

    impl T {
        fn new(n: usize) -> Self {
            let mut t = Self { room: Room::new(), ids: Vec::new(), seq: 0, counter: 0 };
            for i in 0..n {
                let id = [u8::try_from(i + 1).unwrap(); 8];
                t.ids.push(id);
                let no = u32::try_from(i + 1).unwrap();
                t.seq += 1;
                t.room.joined(t.seq, no);
                t.op(i, Op::Hello { name: format!("p{i}"), public: [0; 32], latency_ms: 10, creator: i == 0 }, 0);
            }
            t
        }
        fn op(&mut self, who: usize, op: Op, now: u64) {
            self.seq += 1;
            let no = u32::try_from(who + 1).unwrap();
            self.room.apply(self.seq, no, self.ids[who], op, now);
        }
        fn add(&mut self, who: usize, n: usize) -> Vec<EntryId> {
            let mut entries = Vec::new();
            for _ in 0..n {
                self.counter += 1;
                entries.push((self.counter, Track { id: u64::from(self.counter), title: format!("t{}", self.counter), duration: 180, ..Track::default() }));
            }
            let ids = entries.iter().map(|e| (self.ids[who], e.0)).collect();
            self.op(who, Op::Add { entries, after: After::End, seed: 1 }, 0);
            ids
        }
        fn order(&self) -> Vec<EntryId> {
            self.room.queue.iter().map(|e| e.id).collect()
        }
        fn current(&self) -> Option<EntryId> {
            self.room.current().map(|e| e.id)
        }
        /// Plays `e` from the start; everyone reports ready, the coordinator starts it at `at`.
        fn playing(&mut self, e: EntryId, at: u64) {
            self.op(0, Op::PlayEntry { entry: e, pos: 0.0, play: true }, at);
            let prep = self.prep().unwrap();
            for i in 0..self.ids.len() {
                self.op(i, Op::Ready { prep, duration_ms: 180_000 }, at);
            }
            self.op(0, Op::Start { prep, at }, at);
            assert!(matches!(self.room.play, Play::Playing { .. }));
        }
        fn prep(&self) -> Option<u64> {
            match self.room.play {
                Play::Preparing { prep, .. } => Some(prep),
                _ => None,
            }
        }
        fn due(&self, now: u64) -> Vec<Op> {
            self.room.due(self.ids[0], now, self.room.lead_us(), &HashMap::new())
        }
    }

    fn json(r: &Room) -> String {
        serde_json::to_string(r).unwrap()
    }

    #[test]
    fn the_same_ops_give_the_same_room() {
        let mut a = T::new(3);
        let mut b = T::new(3);
        let ids = a.add(0, 10);
        b.add(0, 10);
        let mut seed = 99u64;
        for step in 0..200u64 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let who = usize::try_from(seed >> 62).unwrap() % 3;
            let e = ids[usize::try_from(seed >> 40).unwrap() % ids.len()];
            let cur = a.current().unwrap_or(e);
            let op = match (seed >> 33) % 9 {
                0 => Op::PlayEntry { entry: e, pos: 1.0, play: true },
                1 => Op::Next { expect: cur },
                2 => Op::Prev { expect: cur },
                3 => Op::Remove { entry: e },
                4 => Op::Move { entry: e, after: After::Start },
                5 => Op::SetShuffle { on: seed & 1 == 0, seed },
                6 => Op::Pause { expect: cur, pos: 2.0 },
                7 => Op::Resume { expect: cur, pos: 2.0, at: step * S },
                _ => Op::Seek { expect: cur, pos: 3.0, at: step * S },
            };
            a.op(who, op.clone(), step * S);
            b.op(who, op, step * S);
        }
        assert_eq!(json(&a.room), json(&b.room));
    }

    #[test]
    fn two_nexts_for_the_same_entry_skip_once() {
        let mut t = T::new(2);
        let e = t.add(0, 3);
        t.playing(e[0], 0);
        t.op(0, Op::Next { expect: e[0] }, S);
        t.op(1, Op::Next { expect: e[0] }, S);
        assert_eq!(t.current(), Some(e[1]));
    }

    #[test]
    fn a_late_seek_does_not_hit_the_next_song() {
        let mut t = T::new(2);
        let e = t.add(0, 3);
        t.playing(e[0], 0);
        t.op(0, Op::Next { expect: e[0] }, S);
        let before = json(&t.room);
        t.op(1, Op::Seek { expect: e[0], pos: 100.0, at: 2 * S }, 2 * S);
        assert_eq!(json(&t.room).replace(&format!("\"last_seq\":{}", t.seq), ""), before.replace(&format!("\"last_seq\":{}", t.seq - 1), ""));
    }

    #[test]
    fn ops_on_removed_entries_are_ignored() {
        let mut t = T::new(1);
        let e = t.add(0, 4);
        t.playing(e[0], 0);
        t.op(0, Op::Remove { entry: e[2] }, 0);
        assert_eq!(t.order(), vec![e[0], e[1], e[3]]);
        t.op(0, Op::Move { entry: e[2], after: After::Start }, 0);
        t.op(0, Op::PlayEntry { entry: e[2], pos: 0.0, play: true }, 0);
        assert_eq!(t.order(), vec![e[0], e[1], e[3]]);
        assert_eq!(t.current(), Some(e[0]));
        assert!(matches!(t.room.play, Play::Playing { .. }));
    }

    #[test]
    fn the_current_song_is_not_removed() {
        let mut t = T::new(1);
        let e = t.add(0, 2);
        t.playing(e[0], 0);
        t.op(0, Op::Remove { entry: e[0] }, 0);
        assert_eq!(t.order(), e);
    }

    #[test]
    fn a_stale_ready_does_not_count() {
        let mut t = T::new(2);
        let e = t.add(0, 2);
        t.op(0, Op::PlayEntry { entry: e[0], pos: 0.0, play: true }, 0);
        let old = t.prep().unwrap();
        t.op(0, Op::PlayEntry { entry: e[0], pos: 0.0, play: true }, 0);
        t.op(1, Op::Ready { prep: old, duration_ms: 1 }, 0);
        let Play::Preparing { ready, .. } = &t.room.play else { panic!() };
        assert!(ready.is_empty());
    }

    #[test]
    fn start_waits_for_everyone_or_five_seconds() {
        let mut t = T::new(3);
        let e = t.add(0, 2);
        t.op(1, Op::PlayEntry { entry: e[0], pos: 0.0, play: true }, 10 * S);
        let prep = t.prep().unwrap();
        t.op(0, Op::Ready { prep, duration_ms: 180_000 }, 10 * S);
        t.op(1, Op::Ready { prep, duration_ms: 180_000 }, 10 * S);
        assert!(t.due(11 * S).is_empty());
        let lead = t.room.lead_us();
        let due = t.due(15 * S);
        assert!(matches!(due.as_slice(), [Op::Start { prep: p, at }] if *p == prep && *at == 15 * S + lead), "{}", serde_json::to_string(&due).unwrap());
        t.op(2, Op::Ready { prep, duration_ms: 180_000 }, 11 * S);
        assert!(matches!(t.due(11 * S).as_slice(), [Op::Start { at, .. }] if *at == 11 * S + lead));
    }

    #[test]
    fn the_lead_follows_the_slowest_member_within_bounds() {
        let mut t = T::new(2);
        // the slowest output, and the time the word takes to reach everyone and be acted on
        assert_eq!(t.room.lead_us(), 10_000 + 250_000);
        t.op(1, Op::Latency { ms: 250 }, 0);
        assert_eq!(t.room.lead_us(), 250_000 + 250_000);
        t.op(1, Op::Latency { ms: 3000 }, 0);
        assert_eq!(t.room.lead_us(), 1_000_000);
    }

    #[test]
    fn all_unavailable_moves_on() {
        let mut t = T::new(2);
        let e = t.add(0, 2);
        t.op(0, Op::PlayEntry { entry: e[0], pos: 0.0, play: true }, 0);
        let prep = t.prep().unwrap();
        t.op(0, Op::Unavailable { prep }, 0);
        t.op(1, Op::Unavailable { prep }, 0);
        assert!(matches!(t.due(0).as_slice(), [Op::PlayEntry { entry, pos, play: true }] if *entry == e[1] && *pos == 0.0));
    }

    #[test]
    fn the_song_ends_on_the_room_clock() {
        let mut t = T::new(2);
        let e = t.add(0, 2);
        let at = 100 * S;
        t.playing(e[0], at);
        assert!(t.due(at + 179_900_000).is_empty());
        let end = at + 180 * S;
        assert!(matches!(t.due(end).as_slice(), [Op::Advanced { from, to: Some(to), at }] if *from == e[0] && *to == e[1] && *at == end));
        t.op(0, Op::Advanced { from: e[0], to: Some(e[1]), at: end }, end);
        assert!(matches!(t.room.play, Play::Playing { entry, pos, at } if entry == e[1] && pos == 0.0 && at == end));
    }

    #[test]
    fn a_seek_moves_the_end() {
        let mut t = T::new(1);
        let e = t.add(0, 2);
        t.playing(e[0], 0);
        t.op(0, Op::Seek { expect: e[0], pos: 170.0, at: 10 * S }, 10 * S);
        assert!(t.due(19 * S).is_empty());
        assert!(matches!(t.due(20 * S).as_slice(), [Op::Advanced { at, .. }] if *at == 20 * S));
    }

    #[test]
    fn repeat_one_plays_the_song_again_and_the_end_of_the_queue_stops() {
        let mut t = T::new(1);
        let e = t.add(0, 1);
        t.playing(e[0], 0);
        assert!(matches!(t.due(180 * S).as_slice(), [Op::Advanced { to: None, .. }]));
        t.op(0, Op::Advanced { from: e[0], to: None, at: 180 * S }, 180 * S);
        assert!(matches!(t.room.play, Play::Paused { entry, pos } if entry == e[0] && pos == 0.0));
        t.op(0, Op::SetRepeat(RepeatMode::One), 0);
        t.playing(e[0], 200 * S);
        assert!(matches!(t.due(380 * S).as_slice(), [Op::Advanced { to: Some(to), .. }] if *to == e[0]));
    }

    #[test]
    fn repeat_all_wraps_around() {
        let mut t = T::new(1);
        let e = t.add(0, 2);
        t.op(0, Op::SetRepeat(RepeatMode::All), 0);
        assert_eq!(t.room.next_after(e[1]), Some(e[0]));
        assert_eq!(t.room.prev_before(e[0]), Some(e[1]));
        t.op(0, Op::SetRepeat(RepeatMode::Off), 0);
        assert_eq!(t.room.next_after(e[1]), None);
        assert_eq!(t.room.prev_before(e[0]), None);
    }

    #[test]
    fn strangers_without_hello_do_not_count() {
        let mut t = T::new(2);
        let e = t.add(0, 1);
        t.seq += 1;
        t.room.joined(t.seq, 7);
        t.op(0, Op::PlayEntry { entry: e[0], pos: 0.0, play: true }, 0);
        let prep = t.prep().unwrap();
        t.op(0, Op::Ready { prep, duration_ms: 1000 }, 0);
        t.op(1, Op::Ready { prep, duration_ms: 1000 }, 0);
        assert!(matches!(t.due(0).as_slice(), [Op::Start { .. }]));
        // nor are their ops applied
        t.seq += 1;
        t.room.apply(t.seq, 7, [9; 8], Op::Pause { expect: e[0], pos: 0.0 }, 0);
        assert!(matches!(t.room.play, Play::Preparing { play: true, .. }));
    }

    #[test]
    fn only_the_coordinator_starts() {
        let mut t = T::new(2);
        let e = t.add(0, 1);
        t.op(0, Op::PlayEntry { entry: e[0], pos: 0.0, play: true }, 0);
        let prep = t.prep().unwrap();
        t.op(1, Op::Start { prep, at: 5 }, 0);
        assert!(matches!(t.room.play, Play::Preparing { .. }));
        assert!(t.room.due(t.ids[1], 10 * S, 0, &HashMap::new()).is_empty());
    }

    #[test]
    fn the_oldest_member_takes_over() {
        let mut t = T::new(3);
        assert_eq!(t.room.coordinator(), Some(t.ids[0]));
        t.seq += 1;
        t.room.left(t.seq, 1);
        assert_eq!(t.room.coordinator(), Some(t.ids[1]), "at once");
        assert_eq!(t.room.creator, Some(t.ids[0]), "the creator may still come back");
        let left_at = HashMap::from([(t.ids[0], 0u64)]);
        let due = t.room.due(t.ids[1], FORGET_AFTER_US, t.room.lead_us(), &left_at);
        assert!(matches!(due.as_slice(), [Op::Forget { sender }] if *sender == t.ids[0]));
        t.op(1, Op::Forget { sender: t.ids[0] }, FORGET_AFTER_US);
        assert_eq!(t.room.creator, Some(t.ids[1]));
        assert_eq!(t.room.members.len(), 2);
    }

    #[test]
    fn a_length_is_taken_once() {
        let mut t = T::new(2);
        let ids = t.add(0, 2);
        t.op(1, Op::Length { entry: ids[0], ms: 181_500 }, 0);
        t.op(0, Op::Length { entry: ids[0], ms: 1 }, 0);
        t.op(0, Op::Length { entry: ids[1], ms: 0 }, 0);
        assert_eq!(t.room.queue[0].duration_ms, Some(181_500));
        assert_eq!(t.room.queue[1].duration_ms, None, "nothing is no length");
    }

    #[test]
    fn a_reconnect_keeps_the_member() {
        let mut t = T::new(2);
        t.seq += 1;
        t.room.left(t.seq, 2);
        t.seq += 1;
        t.room.joined(t.seq, 5);
        t.seq += 1;
        t.room.apply(t.seq, 5, t.ids[1], Op::Hello { name: "p1".into(), public: [0; 32], latency_ms: 10, creator: true }, 0);
        assert_eq!(t.room.members.len(), 2);
        let m = t.room.members.iter().find(|m| m.sender == t.ids[1]).unwrap();
        assert_eq!(m.server_no, Some(5));
        assert_eq!(m.left_seq, None);
        assert_eq!(t.room.creator, Some(t.ids[0]), "claiming to be the creator changes nothing");
    }

    #[test]
    fn shuffle_off_restores_the_order() {
        let mut t = T::new(1);
        let e = t.add(0, 8);
        t.playing(e[0], 0);
        t.op(0, Op::SetShuffle { on: true, seed: 7 }, 0);
        assert_ne!(t.order(), e);
        assert_eq!(t.order()[0], e[0], "the current song stays first");
        let more = t.add(0, 2);
        t.op(0, Op::SetShuffle { on: false, seed: 0 }, 0);
        let mut want = e.clone();
        want.extend(more);
        assert_eq!(t.order(), want);
    }

    #[test]
    fn songs_put_next_come_next() {
        let mut t = T::new(1);
        let e = t.add(0, 3);
        t.playing(e[1], 0);
        t.counter += 1;
        let next = (t.ids[0], t.counter);
        t.op(0, Op::Add { entries: vec![(t.counter, Track::default())], after: After::Current, seed: 0 }, 0);
        assert_eq!(t.order(), vec![e[0], e[1], next, e[2]]);
        assert_eq!(t.room.queue[2].added_by, t.ids[0]);
    }

    #[test]
    fn queue_is_capped() {
        let mut t = T::new(1);
        t.add(0, 3000);
        assert_eq!(t.room.queue.len(), MAX_QUEUE);
    }

    #[test]
    fn pause_while_preparing_starts_paused() {
        let mut t = T::new(1);
        let e = t.add(0, 1);
        t.op(0, Op::PlayEntry { entry: e[0], pos: 5.0, play: true }, 0);
        let prep = t.prep().unwrap();
        t.op(0, Op::Pause { expect: e[0], pos: 5.0 }, 0);
        t.op(0, Op::Start { prep, at: 0 }, 0);
        assert!(matches!(t.room.play, Play::Paused { entry, pos } if entry == e[0] && pos == 5.0));
    }

    #[test]
    fn pause_resume_and_seek() {
        let mut t = T::new(1);
        let e = t.add(0, 1);
        t.playing(e[0], 0);
        t.op(0, Op::Pause { expect: e[0], pos: 30.0 }, 30 * S);
        assert!(matches!(t.room.play, Play::Paused { pos, .. } if pos == 30.0));
        t.op(0, Op::Seek { expect: e[0], pos: 60.0, at: 40 * S }, 40 * S);
        assert!(matches!(t.room.play, Play::Paused { pos, .. } if pos == 60.0));
        t.op(0, Op::Resume { expect: e[0], pos: 60.0, at: 50 * S }, 50 * S);
        assert!(matches!(t.room.play, Play::Playing { pos, at, .. } if pos == 60.0 && at == 50 * S));
    }

    #[test]
    fn the_creator_removes_people() {
        let mut t = T::new(3);
        t.op(1, Op::Kicked { sender: t.ids[2] }, 0);
        assert_eq!(t.room.members.len(), 3, "only the creator may");
        t.op(0, Op::Kicked { sender: t.ids[2] }, 0);
        assert_eq!(t.room.members.len(), 2);
    }

    #[test]
    fn settings_come_from_the_creator_only() {
        let mut t = T::new(2);
        let on = Settings { direct: true, discord: true };
        t.op(1, Op::Settings(on), 0);
        assert_eq!(t.room.settings, Settings::default(), "only the creator may");
        t.op(0, Op::Settings(on), 0);
        assert_eq!(t.room.settings, on);
    }

    #[test]
    fn a_room_from_an_older_app_reads_with_default_settings() {
        let mut v = serde_json::to_value(Room::new()).unwrap();
        v.as_object_mut().unwrap().remove("settings");
        let room: Room = serde_json::from_value(v).unwrap();
        assert_eq!(room.settings, Settings::default());
    }

    #[test]
    fn settings_travel_in_a_snapshot() {
        let mut t = T::new(1);
        t.op(0, Op::Settings(Settings { direct: true, discord: false }), 0);
        let copy: Room = serde_json::from_str(&serde_json::to_string(&t.room).unwrap()).unwrap();
        assert_eq!(copy.settings, Settings { direct: true, discord: false });
    }
}

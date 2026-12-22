//! Following the room: from the room's state, the room clock and what the own audio engine has
//! reported, what the engine should do next and what to tell the room. Pure logic, no I/O: the app
//! carries the actions out.

use std::time::{Duration, Instant};

use super::clock::RoomClock;
use super::room::{EntryId, Op, Play, Room};
use crate::model::Track;

/// How far off the room the own playback may be before it is moved (s).
pub const DRIFT_LIMIT: f64 = 0.080;
/// After a correction, no other for this long: a seek is not exact either.
pub const DRIFT_LOCKOUT: Duration = Duration::from_secs(3);
/// Buffered audio that counts as ready (s). The spec says 2 s, but a deck's ring holds only about
/// one second at 96 kHz; the stream keeps loading ahead of it anyway.
pub const READY_SECS: f64 = 0.5;
/// A parked engine starts on the room's moment if it is at least the output's latency and this
/// much away (the audio thread takes the word at its next buffer).
const PARKED_SLACK: Duration = Duration::from_millis(20);
/// The output's latency before the engine has said it (as slow as most outputs).
const UNKNOWN_LATENCY: Duration = Duration::from_millis(100);
/// A start or correction is planned at least this far ahead: the engine rebuilds its deck for it,
/// and a start it is not ready for would land late.
pub const START_MARGIN: Duration = Duration::from_millis(400);
/// The room may say the next song plays a moment before the engine switched to it by itself.
pub const GAPLESS_GRACE: Duration = Duration::from_millis(500);

#[derive(Debug)]
pub enum Action {
    /// Load the song paused at `pos` (s).
    Load { track: Box<Track>, pos: f64 },
    /// Have this entry ready, for a gapless start once the current one ends.
    Preload { entry: EntryId },
    ClearPreload,
    /// Play from `pos` so that it is heard at `at`.
    StartAt { at: Instant, pos: f64 },
    Pause,
    /// Jump to `pos`: a correction of drift, or a paused song moved.
    Seek { pos: f64 },
    Report(Op),
    /// The song is not available here: stay silent.
    Silence,
}

/// What the app knows about its engine.
#[derive(Default, Clone)]
pub struct EngineState {
    /// The track the engine has (loaded or playing).
    pub track_id: Option<u64>,
    /// Its exact length (s), once the decoder knows it.
    pub duration: Option<f64>,
    /// Seconds of it in the buffer while it waits to start.
    pub buffered: f64,
    /// All of it is in the buffer.
    pub finished_buffer: bool,
    /// It could not be loaded or played.
    pub failed: bool,
    pub playing: bool,
    /// The position heard at that moment.
    pub timing: Option<(f64, Instant)>,
    /// The device was opened again (another rate): align at once. The app clears it after a step.
    pub reopened: bool,
    /// The engine has no song (it played to the end, or was stopped).
    pub idle: bool,
    /// How long the output takes to play what it is given.
    pub out_latency: Duration,
}

#[derive(Default)]
pub struct Follower {
    /// The entry the engine was told to load.
    loaded: Option<EntryId>,
    /// The song change last seen, and whether it was answered.
    prep: Option<u64>,
    reported: bool,
    /// The room's anchor (entry, pos bits, at) the engine was started on or found in line with.
    started: Option<(EntryId, u64, u64)>,
    preloaded: Option<EntryId>,
    last_fix: Option<Instant>,
    /// Where the engine waits, not playing (entry, pos bits): loaded or moved there. A start from
    /// that very spot needs no seek, so it can be as soon as the room says.
    parked: Option<(EntryId, u64)>,
    /// The entry whose exact length was told to the room.
    told_length: Option<EntryId>,
}

/// Seconds between two room times (µs), negative if `b` comes first.
#[allow(clippy::cast_precision_loss, reason = "µs over hours fit an f64 exactly enough")]
fn secs_between(a: u64, b: u64) -> f64 {
    if b >= a {
        (b - a) as f64 / 1e6
    } else {
        -((a - b) as f64 / 1e6)
    }
}

impl Follower {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn step(&mut self, room: &Room, clock: &impl RoomClock, engine: &EngineState, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        let Some(entry) = room.current() else {
            if engine.playing {
                out.push(Action::Pause);
            }
            return out;
        };
        let id = entry.id;
        let has_track = engine.track_id == Some(entry.track.id);
        match &room.play {
            Play::Idle => {}
            Play::Preparing { prep, pos, .. } => {
                if self.prep != Some(*prep) {
                    self.prep = Some(*prep);
                    self.reported = false;
                    self.loaded = Some(id);
                    self.started = None;
                    self.preloaded = None;
                    self.parked = Some((id, pos.to_bits()));
                    out.push(Action::Load { track: Box::new(entry.track.clone()), pos: *pos });
                    return out;
                }
                if !self.reported {
                    if engine.failed {
                        self.reported = true;
                        out.push(Action::Report(Op::Unavailable { prep: *prep }));
                        out.push(Action::Silence);
                    } else if has_track && (engine.buffered >= READY_SECS || engine.finished_buffer) {
                        self.reported = true;
                        let secs = engine.duration.unwrap_or_else(|| f64::from(entry.track.duration));
                        // a song lasts far less than u32::MAX ms
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to 0..u32::MAX")]
                        let duration_ms = (secs * 1000.0).round().clamp(0.0, f64::from(u32::MAX)) as u32;
                        out.push(Action::Report(Op::Ready { prep: *prep, duration_ms }));
                    }
                }
            }
            Play::Playing { pos, at, .. } => {
                let Some(room_now) = clock.room_now(now) else { return out };
                let expected_now = pos + secs_between(*at, room_now).max(0.0);
                let length = room.current().and_then(|e| e.duration_ms.or_else(|| (e.track.duration > 0).then(|| e.track.duration.saturating_mul(1000))));
                // the engine is at the end of the song by its own count (it ran out, or went on to the
                // next one), and the room is about to say so: nothing to load
                let near_end = length.is_some_and(|ms| expected_now >= f64::from(ms) / 1000.0 - GAPLESS_GRACE.as_secs_f64());
                let other_song = engine.track_id.is_some() && !has_track && engine.playing;
                if self.loaded == Some(id) && near_end && (engine.idle || other_song) {
                    return out;
                }
                // (a song that failed here stays silent until the room moves on)
                let reload = self.loaded != Some(id) || (!engine.failed && (engine.idle || other_song));
                if reload {
                    let grace_us = u64::try_from(GAPLESS_GRACE.as_micros()).unwrap_or(u64::MAX);
                    if self.loaded != Some(id) && engine.playing && has_track {
                        // the engine went on to this song by itself (gapless)
                        self.loaded = Some(id);
                        self.preloaded = None;
                    } else if self.loaded != Some(id) && engine.playing && self.preloaded == Some(id) && room_now < at.saturating_add(grace_us) {
                        // the room said so first: the engine gets there by itself in a moment
                        return out;
                    } else {
                        self.loaded = Some(id);
                        self.started = None;
                        self.preloaded = None;
                        self.parked = Some((id, expected_now.to_bits()));
                        out.push(Action::Load { track: Box::new(entry.track.clone()), pos: expected_now });
                        return out;
                    }
                }
                if engine.failed {
                    return out;
                }
                // a start the engine has time to get ready for: at the room's moment, or a margin on
                // (none if it waits at that very spot already: then it only has to let go)
                let parked = !engine.playing && self.parked == Some((id, pos.to_bits()));
                // (the output still needs its own time: what it is given now is heard that much later)
                let latency = if engine.out_latency.is_zero() { UNKNOWN_LATENCY } else { engine.out_latency };
                let ready_in = if parked { latency + PARKED_SLACK } else { START_MARGIN };
                let margin_us = u64::try_from(START_MARGIN.as_micros()).unwrap_or(0);
                let start = match clock.to_instant(*at) {
                    Some(when) if when >= now + ready_in => Action::StartAt { at: when, pos: *pos },
                    _ => Action::StartAt { at: now + START_MARGIN, pos: pos + secs_between(*at, room_now + margin_us).max(0.0) },
                };
                let anchor = (id, pos.to_bits(), *at);
                let drift = engine.timing.filter(|_| engine.playing && has_track).and_then(|(heard, heard_at)| {
                    let room_then = clock.room_now(heard_at)?;
                    let expected_then = pos + secs_between(*at, room_then);
                    Some(expected_then - heard)
                });
                // a start that the engine cannot keep (nothing to play yet) would only land late
                let can_start = engine.playing || engine.buffered >= READY_SECS || engine.finished_buffer;
                if self.started != Some(anchor) && has_track && !can_start {
                    return out;
                }
                // playing, but not yet saying where (it just went on to this song): wait for that
                if self.started != Some(anchor) && has_track && engine.playing && drift.is_none() {
                    return out;
                }
                if self.started != Some(anchor) && has_track {
                    self.parked = None;
                }
                if self.started == Some(anchor) {
                    if let Some(off) = drift {
                        let locked = self.last_fix.is_some_and(|t| now.saturating_duration_since(t) < DRIFT_LOCKOUT) && !engine.reopened;
                        if off.abs() > DRIFT_LIMIT && !locked {
                            self.last_fix = Some(now);
                            out.push(start);
                        }
                    }
                } else if has_track {
                    self.started = Some(anchor);
                    if !drift.is_some_and(|off| off.abs() <= DRIFT_LIMIT) {
                        self.last_fix = Some(now);
                        out.push(start);
                    }
                }
            }
            Play::Paused { pos, .. } => {
                self.started = None;
                let other_song = engine.track_id.is_some() && !has_track;
                if self.loaded != Some(id) || engine.idle || other_song {
                    self.loaded = Some(id);
                    self.preloaded = None;
                    self.parked = Some((id, pos.to_bits()));
                    out.push(Action::Load { track: Box::new(entry.track.clone()), pos: *pos });
                    return out;
                }
                if engine.playing {
                    out.push(Action::Pause);
                }
                // to the exact spot: the engine stops a little after the room did, and it reports
                // nothing while it waits (a seek while paused costs nothing to hear)
                if self.parked != Some((id, pos.to_bits())) {
                    self.parked = Some((id, pos.to_bits()));
                    out.push(Action::Seek { pos: *pos });
                }
            }
        }
        let settled = matches!(room.play, Play::Playing { .. } | Play::Paused { .. }) && self.loaded == Some(id) && clock.offset().is_some();
        if settled && has_track && entry.duration_ms.is_none() && self.told_length != Some(id) {
            if let Some(secs) = engine.duration.filter(|d| *d > 0.0) {
                self.told_length = Some(id);
                // a song lasts far less than u32::MAX ms
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to 0..u32::MAX")]
                let ms = (secs * 1000.0).round().clamp(0.0, f64::from(u32::MAX)) as u32;
                out.push(Action::Report(Op::Length { entry: id, ms }));
            }
        }
        if settled {
            // one song over and over: it starts again from the room's word, nothing to preload
            let next = room.next_after(id).filter(|n| *n != id && room.repeat != crate::config::RepeatMode::One);
            if self.preloaded != next {
                if self.preloaded.is_some() {
                    out.push(Action::ClearPreload);
                }
                if let Some(n) = next.filter(|n| room.queue.iter().any(|e| e.id == *n)) {
                    out.push(Action::Preload { entry: n });
                }
                self.preloaded = next;
            }
        }
        out
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp, reason = "positions are copied around or computed from round numbers")]
mod tests {
    use super::*;
    use crate::jam::clock::Clock;
    use crate::jam::room::{Entry, Play};
    use crate::jam::seal::SenderId;
    use std::collections::BTreeSet;

    const ME: SenderId = [1; 8];

    fn room(n: u32) -> Room {
        let mut r = Room::new();
        for i in 1..=n {
            r.queue.push(Entry { id: (ME, i), track: Track { id: u64::from(i), duration: 200, ..Track::default() }, added_by: ME, duration_ms: None });
        }
        r
    }

    /// A clock whose room time is `ahead` µs (plus 100 s, so the room has a past) ahead of its
    /// local time.
    fn clock(ahead: i64) -> Clock {
        let mut c = Clock::new();
        c.sample(1_000_000, 101_000_500u64.checked_add_signed(ahead).unwrap(), 1_001_000);
        c
    }

    fn engine(track: Option<u64>) -> EngineState {
        EngineState { track_id: track, ..EngineState::default() }
    }

    /// An engine that waits with enough of the song in its buffer.
    fn buffered(track: u64) -> EngineState {
        EngineState { track_id: Some(track), buffered: READY_SECS, ..EngineState::default() }
    }

    fn preparing(r: &mut Room, entry: u32, pos: f64) {
        r.play = Play::Preparing { prep: 9, entry: (ME, entry), pos, play: true, ready: BTreeSet::new(), missing: BTreeSet::new(), since: 0 };
    }

    fn starts(a: &[Action]) -> Vec<(Instant, f64)> {
        a.iter().filter_map(|a| if let Action::StartAt { at, pos } = a { Some((*at, *pos)) } else { None }).collect()
    }

    fn seeks(a: &[Action]) -> Vec<f64> {
        a.iter().filter_map(|a| if let Action::Seek { pos } = a { Some(*pos) } else { None }).collect()
    }

    #[test]
    fn a_new_song_loads_paused_and_reports_ready_once() {
        let mut r = room(2);
        preparing(&mut r, 1, 12.0);
        let c = clock(0);
        let mut f = Follower::new();
        let now = Instant::now();
        let a = f.step(&r, &c, &engine(None), now);
        assert!(matches!(a.as_slice(), [Action::Load { track, pos }] if track.id == 1 && *pos == 12.0));
        assert!(f.step(&r, &c, &engine(None), now).is_empty(), "loaded once");
        let mut e = engine(Some(1));
        e.buffered = 0.2;
        assert!(f.step(&r, &c, &e, now).iter().all(|a| !matches!(a, Action::Report(_))), "not enough yet");
        e.buffered = READY_SECS;
        e.duration = Some(200.5);
        let a = f.step(&r, &c, &e, now);
        assert!(a.iter().any(|a| matches!(a, Action::Report(Op::Ready { prep: 9, duration_ms: 200_500 }))));
        assert!(f.step(&r, &c, &e, now).iter().all(|a| !matches!(a, Action::Report(_))), "reported once");
    }

    #[test]
    fn a_whole_short_song_in_the_buffer_is_ready_too() {
        let mut r = room(1);
        preparing(&mut r, 1, 0.0);
        let c = clock(0);
        let mut f = Follower::new();
        f.step(&r, &c, &engine(None), Instant::now());
        let mut e = engine(Some(1));
        e.finished_buffer = true;
        assert!(f.step(&r, &c, &e, Instant::now()).iter().any(|a| matches!(a, Action::Report(Op::Ready { .. }))));
    }

    #[test]
    fn an_unavailable_song_reports_and_stays_silent() {
        let mut r = room(2);
        preparing(&mut r, 1, 0.0);
        let c = clock(0);
        let mut f = Follower::new();
        f.step(&r, &c, &engine(None), Instant::now());
        let mut e = engine(None);
        e.failed = true;
        let a = f.step(&r, &c, &e, Instant::now());
        assert!(a.iter().any(|a| matches!(a, Action::Report(Op::Unavailable { prep: 9 }))));
        assert!(a.iter().any(|a| matches!(a, Action::Silence)));
        r.play = Play::Playing { entry: (ME, 1), pos: 0.0, at: 5_000_000 };
        assert!(starts(&f.step(&r, &c, &e, Instant::now())).is_empty(), "nothing to start");
    }

    #[test]
    fn start_is_planned_on_the_local_clock() {
        let mut r = room(2);
        let c = clock(2_000_000);
        let now = Instant::now();
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 1), pos: 3.0, at: room_now + 600_000 };
        let mut f = Follower::new();
        let mut e = engine(Some(1));
        f.loaded = Some((ME, 1));
        e.buffered = 1.0;
        let s = starts(&f.step(&r, &c, &e, now));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].1, 3.0);
        let lead = s[0].0.duration_since(now);
        assert!(lead.abs_diff(Duration::from_millis(600)) <= Duration::from_micros(2), "{lead:?}");
        assert!(starts(&f.step(&r, &c, &e, now)).is_empty(), "planned once");
    }

    #[test]
    fn latecomers_start_at_the_right_spot() {
        let mut r = room(1);
        let c = clock(0);
        let now = Instant::now();
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 1), pos: 5.0, at: room_now - 10_000_000 };
        let mut f = Follower::new();
        let a = f.step(&r, &c, &engine(None), now);
        assert!(matches!(a.as_slice(), [Action::Load { pos, .. }] if (*pos - 15.0).abs() < 0.01), "loaded where it is now");
        let mut e = engine(Some(1));
        assert!(starts(&f.step(&r, &c, &e, now)).is_empty(), "not before there is something to play");
        e.buffered = READY_SECS;
        let s = starts(&f.step(&r, &c, &e, now));
        assert_eq!(s.len(), 1);
        // a moment ahead, so that the engine is ready for it
        assert_eq!(s[0].0, now + START_MARGIN);
        assert!((s[0].1 - 15.0 - START_MARGIN.as_secs_f64()).abs() < 0.01, "{}", s[0].1);
    }

    #[test]
    fn a_start_too_soon_is_moved_to_the_margin() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 1), pos: 3.0, at: room_now + 100_000 };
        let mut f = Follower::new();
        f.loaded = Some((ME, 1));
        let s = starts(&f.step(&r, &c, &buffered(1), now));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].0, now + START_MARGIN);
        assert!((s[0].1 - (3.0 + START_MARGIN.as_secs_f64() - 0.1)).abs() < 0.001, "{}", s[0].1);
    }

    /// The engine plays song 1 and reports it is `drift` seconds behind the room.
    fn drifting(f: &mut Follower, r: &Room, c: &Clock, drift: f64, now: Instant) -> Vec<Action> {
        let Play::Playing { pos, at, .. } = r.play else { panic!() };
        let mut e = engine(Some(1));
        e.playing = true;
        let room_now = c.room_now(now).unwrap();
        let should = pos + (room_now - at) as f64 / 1e6;
        e.timing = Some((should - drift, now));
        f.step(r, c, &e, now)
    }

    fn settled(r: &mut Room, c: &Clock, now: Instant) -> Follower {
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 1), pos: 0.0, at: room_now - 20_000_000 };
        let mut f = Follower::new();
        f.loaded = Some((ME, 1));
        f.started = Some(((ME, 1), 0.0f64.to_bits(), room_now - 20_000_000));
        f
    }

    #[test]
    fn small_drift_is_left_alone() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        assert_eq!(seeks(&drifting(&mut f, &r, &c, 0.05, now)), Vec::<f64>::new());
    }

    #[test]
    fn drift_seek_has_lockout() {
        let mut r = room(2);
        let c = clock(0);
        let t0 = Instant::now();
        let mut f = settled(&mut r, &c, t0);
        // a correction is a start a moment ahead, not a seek that lands late
        let a = drifting(&mut f, &r, &c, 0.2, t0);
        assert_eq!(seeks(&a), Vec::<f64>::new());
        let s = starts(&a);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].0, t0 + START_MARGIN);
        assert!((s[0].1 - 20.0 - START_MARGIN.as_secs_f64()).abs() < 0.01, "{}", s[0].1);
        assert_eq!(starts(&drifting(&mut f, &r, &c, 0.2, t0 + Duration::from_secs(1))).len(), 0);
        assert_eq!(starts(&drifting(&mut f, &r, &c, 0.2, t0 + Duration::from_secs(3))).len(), 1);
    }

    #[test]
    fn a_reopened_device_is_aligned_at_once() {
        let mut r = room(2);
        let c = clock(0);
        let t0 = Instant::now();
        let mut f = settled(&mut r, &c, t0);
        assert_eq!(starts(&drifting(&mut f, &r, &c, 0.2, t0)).len(), 1);
        let Play::Playing { pos, at, .. } = r.play else { panic!() };
        let now = t0 + Duration::from_secs(1);
        let mut e = engine(Some(1));
        e.playing = true;
        e.reopened = true;
        e.timing = Some((pos + (c.room_now(now).unwrap() - at) as f64 / 1e6 - 0.3, now));
        assert_eq!(starts(&f.step(&r, &c, &e, now)).len(), 1);
    }

    #[test]
    fn a_gapless_switch_is_taken_as_it_is() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        // the engine went on to song 2 by itself, and the room says so a moment later
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 2), pos: 0.0, at: room_now - 100_000 };
        let mut e = engine(Some(2));
        e.playing = true;
        // right after the switch the engine has not said yet where it is in the new song
        let a = f.step(&r, &c, &e, now);
        assert!(starts(&a).is_empty() && seeks(&a).is_empty() && !a.iter().any(|a| matches!(a, Action::Load { .. })), "no restart before it says");
        e.timing = Some((0.1, now));
        let a = f.step(&r, &c, &e, now);
        assert!(starts(&a).is_empty() && seeks(&a).is_empty() && !a.iter().any(|a| matches!(a, Action::Load { .. })), "no restart");
    }

    #[test]
    fn a_seek_by_someone_else_is_planned() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 1), pos: 90.0, at: room_now + 600_000 };
        let mut e = engine(Some(1));
        e.playing = true;
        e.timing = Some((20.0, now));
        let s = starts(&f.step(&r, &c, &e, now));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].1, 90.0);
    }

    #[test]
    fn pausing_stops_the_engine() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        r.play = Play::Paused { entry: (ME, 1), pos: 42.0 };
        let mut e = engine(Some(1));
        e.playing = true;
        e.timing = Some((42.0, now));
        let a = f.step(&r, &c, &e, now);
        assert!(a.iter().any(|a| matches!(a, Action::Pause)));
        // to the exact spot (the engine stops a little later), so that a resume needs no seek
        assert_eq!(seeks(&a), vec![42.0]);
    }

    #[test]
    fn a_parked_song_starts_on_the_dot() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        preparing(&mut r, 1, 3.0);
        let mut f = Follower::new();
        f.step(&r, &c, &engine(None), now);
        // everyone is ready: it starts in 50 ms, sooner than a seek could be ready, but the
        // engine waits at that very spot already
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 1), pos: 3.0, at: room_now + 50_000 };
        let mut e = buffered(1);
        e.out_latency = Duration::from_millis(25);
        let s = starts(&f.step(&r, &c, &e, now));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].1, 3.0);
        assert!(s[0].0.duration_since(now).abs_diff(Duration::from_millis(50)) <= Duration::from_micros(2));
    }

    #[test]
    fn a_parked_start_sooner_than_the_output_can_play_is_moved_on() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        preparing(&mut r, 1, 3.0);
        let mut f = Follower::new();
        f.step(&r, &c, &engine(None), now);
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 1), pos: 3.0, at: room_now + 50_000 };
        // the output plays 80 ms after it is given something: 50 ms from now is too soon
        let mut e = buffered(1);
        e.out_latency = Duration::from_millis(80);
        let s = starts(&f.step(&r, &c, &e, now));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].0, now + START_MARGIN);
        assert!((s[0].1 - 3.35).abs() < 1e-6);
        // nothing known about the output yet: as slow as most
        let mut g = Follower::new();
        preparing(&mut r, 1, 3.0);
        g.step(&r, &c, &engine(None), now);
        r.play = Play::Playing { entry: (ME, 1), pos: 3.0, at: room_now + 50_000 };
        assert_eq!(starts(&g.step(&r, &c, &buffered(1), now))[0].0, now + START_MARGIN);
    }

    #[test]
    fn a_resume_starts_on_the_dot() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        r.play = Play::Paused { entry: (ME, 1), pos: 42.0 };
        f.step(&r, &c, &engine(Some(1)), now);
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 1), pos: 42.0, at: room_now + 60_000 };
        let mut e = buffered(1);
        e.out_latency = Duration::from_millis(25);
        let s = starts(&f.step(&r, &c, &e, now));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].1, 42.0);
    }

    #[test]
    fn a_paused_song_is_moved_once() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        r.play = Play::Paused { entry: (ME, 1), pos: 0.0 };
        // the engine reports no timing while paused: the last one stays where it was
        let mut e = engine(Some(1));
        e.timing = Some((42.0, now));
        assert_eq!(seeks(&f.step(&r, &c, &e, now)), vec![0.0]);
        assert_eq!(seeks(&f.step(&r, &c, &e, now)), Vec::<f64>::new(), "once");
        // one loaded right there is not moved at all
        let mut g = Follower::new();
        g.step(&r, &c, &engine(None), now);
        assert_eq!(seeks(&g.step(&r, &c, &e, now)), Vec::<f64>::new());
        r.play = Play::Paused { entry: (ME, 1), pos: 10.0 };
        assert_eq!(seeks(&f.step(&r, &c, &e, now)), vec![10.0], "moved again");
    }

    #[test]
    fn word_of_the_next_song_before_the_engine_got_there_waits() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        let mut e = engine(Some(1));
        e.playing = true;
        f.step(&r, &c, &e, now);
        // song 2 is preloaded; the coordinator's end came a moment before the engine's own
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 2), pos: 0.0, at: room_now - 50_000 };
        let a = f.step(&r, &c, &e, now);
        assert!(!a.iter().any(|a| matches!(a, Action::Load { .. })), "the engine gets there by itself");
        // it did not: load it after all
        let later = now + GAPLESS_GRACE;
        let a = f.step(&r, &c, &e, later);
        assert!(a.iter().any(|a| matches!(a, Action::Load { track, .. } if track.id == 2)));
    }

    #[test]
    fn a_wrong_song_in_the_engine_is_replaced() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        // the engine went on to song 2 by itself, but the room plays song 1 again
        let mut e = engine(Some(2));
        e.playing = true;
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 1), pos: 0.0, at: room_now - 1_000_000 };
        let a = f.step(&r, &c, &e, now + GAPLESS_GRACE);
        assert!(a.iter().any(|a| matches!(a, Action::Load { track, .. } if track.id == 1)));
    }

    #[test]
    fn an_engine_with_nothing_loads_again() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        let mut e = engine(Some(1));
        e.idle = true;
        let a = f.step(&r, &c, &e, now);
        assert!(matches!(a.as_slice(), [Action::Load { track, pos }] if track.id == 1 && (*pos - 20.0).abs() < 0.01));
    }

    #[test]
    fn the_end_of_a_song_waits_for_the_room() {
        let mut r = room(2);
        let c = clock(300_000_000);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        // 199.8 s into a 200 s song: the engine ran out, the room moves on in a moment
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 1), pos: 0.0, at: room_now - 199_800_000 };
        f.started = Some(((ME, 1), 0.0f64.to_bits(), room_now - 199_800_000));
        let mut e = engine(Some(1));
        e.idle = true;
        assert!(f.step(&r, &c, &e, now).is_empty());
    }

    #[test]
    fn the_exact_length_is_told_once() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        let mut e = engine(Some(1));
        e.playing = true;
        e.duration = Some(25.0);
        let lengths = |a: &[Action]| a.iter().filter(|a| matches!(a, Action::Report(Op::Length { entry, ms: 25_000 }) if *entry == (ME, 1))).count();
        assert_eq!(lengths(&f.step(&r, &c, &e, now)), 1);
        assert_eq!(lengths(&f.step(&r, &c, &e, now)), 0, "once");
        r.queue[0].duration_ms = Some(25_000);
        assert_eq!(lengths(&f.step(&r, &c, &e, now)), 0);
    }

    #[test]
    fn a_song_that_failed_is_not_loaded_again() {
        let mut r = room(2);
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        let mut e = engine(None);
        e.failed = true;
        e.idle = true;
        assert!(!f.step(&r, &c, &e, now).iter().any(|a| matches!(a, Action::Load { .. })));
    }

    #[test]
    fn past_the_end_waits_for_the_room() {
        let mut r = room(2);
        let c = clock(300_000_000);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        // the room thinks the song is still on, 5 s past its end: the coordinator says so soon
        let room_now = c.room_now(now).unwrap();
        r.play = Play::Playing { entry: (ME, 1), pos: 0.0, at: room_now - 205_000_000 };
        let mut e = engine(Some(1));
        e.idle = true;
        assert!(!f.step(&r, &c, &e, now).iter().any(|a| matches!(a, Action::Load { .. })));
    }

    #[test]
    fn repeating_one_song_preloads_nothing() {
        let mut r = room(3);
        r.repeat = crate::config::RepeatMode::One;
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        let mut e = engine(Some(1));
        e.playing = true;
        assert!(!f.step(&r, &c, &e, now).iter().any(|a| matches!(a, Action::Preload { .. })));
    }

    #[test]
    fn the_next_entry_is_preloaded_and_replaced() {
        let mut r = room(3);
        let c = clock(0);
        let now = Instant::now();
        let mut f = settled(&mut r, &c, now);
        let mut e = engine(Some(1));
        e.playing = true;
        let a = f.step(&r, &c, &e, now);
        assert!(a.iter().any(|a| matches!(a, Action::Preload { entry } if *entry == (ME, 2))));
        assert!(!f.step(&r, &c, &e, now).iter().any(|a| matches!(a, Action::Preload { .. })), "once");
        r.queue.swap(1, 2);
        let a = f.step(&r, &c, &e, now);
        assert!(a.iter().any(|a| matches!(a, Action::ClearPreload)));
        assert!(a.iter().any(|a| matches!(a, Action::Preload { entry } if *entry == (ME, 3))));
    }

    #[test]
    fn nothing_moves_before_the_clock_is_known() {
        let mut r = room(2);
        r.play = Play::Playing { entry: (ME, 1), pos: 0.0, at: 5 };
        let c = Clock::new();
        let mut f = Follower::new();
        f.loaded = Some((ME, 1));
        let mut e = engine(Some(1));
        e.playing = true;
        let a = f.step(&r, &c, &e, Instant::now());
        assert!(a.iter().all(|a| matches!(a, Action::Load { .. } | Action::Report(_))), "{}", a.len());
    }
}

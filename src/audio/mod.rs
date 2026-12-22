//! Audio playback engine.
//!
//! A track plays on a "deck": its stream is downloaded in a small window (`stream`), decoded on a
//! thread of its own into a ring buffer about a second long (`decode`), and mixed by the output
//! callback (`output`). Playback starts with the first decoded frames instead of the whole file,
//! the next track is prepared on its own deck while the current one plays, and a seek starts a new
//! deck at that point. This thread drives all of it from the UI's commands.
//!
//! The output runs at the rate the sound server plays at, and at a song's own rate when the server
//! takes that (see `server`): a song is converted at most once, and not at all where it can be
//! avoided. Songs that follow without a crossfade at another rate get the output opened again.

mod decode;
mod output;
#[cfg(target_os = "linux")]
mod server;
mod stream;

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use cpal::traits::{DeviceTrait, HostTrait};

use crate::eq::EqShared;
use crate::manifest::Source;
use crate::model::Track;
use crate::transition::{self, Transition};
#[cfg(test)]
pub use decode::decode_some;

/// Open a connection to where a track's bytes come from (see `stream::warm`).
pub fn warm(source: &Source) {
    match source {
        Source::File(url) => stream::warm(url),
        Source::Segments { init, .. } => stream::warm(init),
        Source::Local(_) => {}
    }
}
#[cfg(test)]
pub use decode::tests::wav as test_wav;
#[cfg(test)]
pub use stream::tests::serve as test_server;
use decode::Feed;
use output::{ClockSnap, MixCmd, MixEv, Output, Slot};

/// How loud a song is mastered (from TIDAL), for volume normalization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loudness {
    /// `ReplayGain`: how much to change the level so songs sound equally loud (dB).
    pub gain_db: f32,
    /// The loudest sample (1.0 = full scale); the gain never pushes it past that.
    pub peak: f32,
    /// The same for the whole album (gain, peak), when TIDAL has it.
    pub album: Option<(f32, f32)>,
}

/// Which loudness songs are brought to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Normalize {
    /// As mastered.
    Off,
    /// Every song about equally loud.
    Track,
    /// Every album about equally loud; its songs keep their differences.
    Album,
}

impl Loudness {
    pub fn from_stream(info: &crate::model::StreamInfo) -> Option<Self> {
        let peak_of = |p: Option<f32>| p.filter(|p| p.is_finite() && *p > 0.0).unwrap_or(1.0);
        let gain_db = info.replay_gain.filter(|g| g.is_finite())?;
        let album = info.album_replay_gain.filter(|g| g.is_finite()).map(|g| (g, peak_of(info.album_peak)));
        Some(Self { gain_db, peak: peak_of(info.peak), album })
    }

    /// The factor for the volume: the gain, limited so the peak does not clip. By album, a song
    /// without album data takes its own.
    pub fn factor(self, normalize: Normalize) -> f32 {
        let (gain_db, peak) = match normalize {
            Normalize::Off => return 1.0,
            Normalize::Track => (self.gain_db, self.peak),
            Normalize::Album => self.album.unwrap_or((self.gain_db, self.peak)),
        };
        let gain = 10f32.powf(gain_db.clamp(-24.0, 12.0) / 20.0);
        let ceiling = if peak > 0.0 { 1.0 / peak } else { 1.0 };
        gain.min(ceiling).clamp(0.05, 4.0)
    }
}

pub enum AudioCmd {
    /// Play a track now (replaces whatever is playing).
    Load {
        source: Source,
        codec: Option<String>,
        track: Box<Track>,
        play: bool,
        quality: String,
        /// Begin this many seconds into the song (0: at the start).
        start_at: f64,
        loudness: Option<Loudness>,
    },
    /// Get the next track ready; the engine switches to it on its own.
    Preload {
        source: Source,
        codec: Option<String>,
        track: Box<Track>,
        quality: String,
        loudness: Option<Loudness>,
    },
    /// Make songs or albums about equally loud (`ReplayGain`), or play them as mastered.
    SetNormalize(Normalize),
    ClearPreload,
    /// Silence whatever plays right now (a skip is under way) without closing the device.
    Halt,
    SetTransition(Transition),
    Pause,
    Toggle,
    Stop,
    Seek(f64),
    /// Play from `pos` (s) so that it is heard at `at`: a start on an exact frame (jams).
    StartAt { at: Instant, pos: f64 },
    SetVolume(f32),
    ListDevices,
    SetDevice(String),
}

pub enum AudioEv {
    Devices(Vec<OutputDevice>),
    Started {
        track: Box<Track>,
        duration: f64,
        quality: String,
        /// The engine moved on to the preloaded track by itself.
        auto: bool,
        /// Length of the crossfade into this track in seconds (0: a cut).
        fade: f32,
        /// Whether it is playing (not paused) right now: what the engine really did.
        playing: bool,
        /// Where in the song it began (0 unless a song is picked up again).
        start: f64,
        /// The stream: its codec, sample rate, channels, bits per sample (lossless only) and loudness.
        codec: Option<String>,
        rate: u32,
        channels: u16,
        bits: Option<u32>,
        loudness: Option<Loudness>,
        /// The output: its rate and sample format ("f32", "i16", …).
        out_rate: u32,
        out_format: String,
    },
    Progress {
        position: f64,
        duration: f64,
    },
    Paused(bool),
    /// With every `Progress` while playing: `position` is heard at `audible_at`.
    Timing { position: f64, audible_at: Instant },
    /// While the current track waits paused: how much of it is buffered (s), and whether all of it.
    Buffered { track_id: u64, secs: f64, complete: bool },
    /// The next track could not be prepared.
    PreloadFailed { track_id: u64 },
    Ended,
    OutputFailed,
    Error(String),
}

/// Handle used by the UI thread.
pub struct Audio {
    tx: Sender<AudioCmd>,
    rx: Receiver<AudioEv>,
}

impl Audio {
    pub fn spawn(volume: f32, device: String, eq: Arc<EqShared>, transition: Transition, normalize: Normalize) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("oxytide-audio".into())
            .spawn(move || audio_thread(&cmd_rx, &Events(ev_tx), volume, device, eq, transition, normalize));
        if let Err(e) = spawned {
            log::error!("no audio thread: {e}");
        }
        Self { tx: cmd_tx, rx: ev_rx }
    }

    pub fn send(&self, cmd: AudioCmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn try_recv(&self) -> Option<AudioEv> {
        self.rx.try_recv().ok()
    }
}

/// Events for the app, which is woken for each.
struct Events(Sender<AudioEv>);

impl Events {
    fn send(&self, ev: AudioEv) {
        // the position: the window shows it moving by itself and picks this up with its next frame
        let quiet = matches!(ev, AudioEv::Progress { .. } | AudioEv::Timing { .. } | AudioEv::Buffered { .. });
        let _ = self.0.send(ev);
        if quiet {
            crate::wake::nudge();
        } else {
            crate::wake::wake();
        }
    }
}

/// What to play: a track and where its audio is.
#[derive(Clone)]
struct Request {
    source: Source,
    codec: Option<String>,
    track: Box<Track>,
    quality: String,
    loudness: Option<Loudness>,
}

/// A track on its way to the speakers.
struct Deck {
    id: u64,
    req: Request,
    feed: Feed,
    /// Frames the output has taken from this deck.
    played: Arc<AtomicU64>,
    /// The `Started` still to send once the decoder knows the track: (auto, fade, playing).
    announce: Option<(bool, f32, bool)>,
    /// Where the deck began in the track, until the decoder says exactly.
    begin: f64,
    /// The rate its decoder writes at; 0 until the engine picks it (see `Engine::settle`).
    out_rate: Arc<AtomicU32>,
    /// Its slot while the mixer does not have it: until its rate is picked, and for a next deck at
    /// another rate, until the current one has ended.
    held: Option<Slot>,
}

impl Deck {
    fn position(&self, rate: u32) -> f64 {
        let start = self.feed.status.ready().map_or(self.begin, |r| r.start);
        start + self.played.load(Ordering::Relaxed) as f64 / f64::from(rate)
    }

    fn duration(&self) -> f64 {
        self.feed.status.ready().map_or(f64::from(self.req.track.duration), |r| r.duration)
    }
}

/// Ring buffers hold a second of stereo at this rate (two at CD rate, half of one at 192 kHz).
const RING_RATE: u32 = 96_000;

/// Which rate a song is played at (see `server`).
#[derive(Default)]
struct Rates {
    /// The sound server's clock, and when it was asked (it is asked again after a while).
    #[cfg(target_os = "linux")]
    clock: Option<(Option<server::Clock>, Instant)>,
}

impl Rates {
    /// The output rate for a song at `rate` on `device`; `None`: the device's own.
    #[cfg(target_os = "linux")]
    fn for_song(&mut self, rate: u32, device: &str) -> Option<u32> {
        // a device of cpal's, without a sound server in between: it keeps its own rate
        if device.starts_with(CPAL_PREFIX) {
            return None;
        }
        if self.clock.as_ref().is_none_or(|(_, at)| at.elapsed() > Duration::from_secs(30)) {
            #[allow(unused_mut)]
            let mut clock = server::clock();
            // debug builds: `OXYTIDE_CLOCK=48000:44100,96000` stands in for the server's settings
            #[cfg(debug_assertions)]
            if let Some((default, allowed)) = std::env::var("OXYTIDE_CLOCK").ok().as_deref().and_then(|v| v.split_once(':')) {
                if let Ok(default) = default.parse() {
                    clock = Some(server::Clock { default, allowed: allowed.split(',').filter_map(|r| r.parse().ok()).collect() });
                }
            }
            log::debug!("sound server clock: {clock:?}");
            self.clock = Some((clock, Instant::now()));
        }
        self.clock.as_ref().and_then(|(clock, _)| clock.as_ref()).map(|c| c.rate_for(rate))
    }

    /// Elsewhere the system mixer converts to its own rate anyway: the device keeps it.
    #[cfg(not(target_os = "linux"))]
    #[allow(clippy::unused_self, reason = "only Linux asks its sound server")]
    fn for_song(&mut self, _rate: u32, _device: &str) -> Option<u32> {
        None
    }
}

struct Engine {
    output: Option<Output>,
    /// The rate the output was opened for (it may run at another if the device did not take it).
    asked: Option<u32>,
    rates: Rates,
    device_name: String,
    volume: f32,
    normalize: Normalize,
    eq: Arc<EqShared>,
    transition: Transition,
    cur: Option<Deck>,
    next: Option<Deck>,
    /// Decks that fade out after a crossfade, until the mixer is done with them.
    fading: Vec<Deck>,
    /// The crossfade into the next deck was sent to the mixer.
    planned: bool,
    paused: bool,
    next_id: u64,
    last_progress: Instant,
    /// A start on an exact frame that waits for the current deck to reach the mixer.
    start_at: Option<Instant>,
    last_buffered: Instant,
    /// The buffer last told (deck, s, complete): only news is sent (a new deck is news).
    told_buffer: Option<(u64, f64, bool)>,
}

impl Engine {
    fn new(volume: f32, device_name: String, eq: Arc<EqShared>, transition: Transition, normalize: Normalize) -> Self {
        Self {
            output: None,
            asked: None,
            rates: Rates::default(),
            device_name,
            volume,
            normalize,
            eq,
            transition,
            cur: None,
            next: None,
            fading: Vec::new(),
            planned: false,
            paused: false,
            next_id: 0,
            last_progress: Instant::now(),
            start_at: None,
            last_buffered: Instant::now(),
            told_buffer: None,
        }
    }

    fn level(&self, loudness: Option<Loudness>) -> f32 {
        loudness.map_or(1.0, |l| l.factor(self.normalize))
    }

    /// The output, opened for `rate` (the device's own for `None`) on first use.
    fn ensure_output(&mut self, rate: Option<u32>) -> Result<u32> {
        if let Some(out) = &self.output {
            return Ok(out.rate);
        }
        let device = output::device(&self.device_name)?;
        let out = Output::open(&device, rate, self.volume, &self.eq)?;
        #[cfg(target_os = "linux")]
        if !self.device_name.is_empty() && !self.device_name.starts_with(CPAL_PREFIX) {
            route(self.device_name.clone(), &out);
        }
        let opened = out.rate;
        self.output = Some(out);
        self.asked = rate;
        Ok(opened)
    }

    /// The output for `rate`, opened again if it was opened for another. Only while the mixer
    /// has nothing that is still to be heard: that goes with the old output.
    fn output_at(&mut self, rate: Option<u32>) -> Result<u32> {
        if let (Some(out), Some(rate)) = (&self.output, rate) {
            if out.rate != rate && self.asked != Some(rate) {
                log::info!("audio output opened again, for {rate} Hz");
                self.output = None;
                self.fading.clear();
            }
        }
        self.ensure_output(rate)
    }

    /// The rate the output will run at when asked for `rate`: a rate the device did not take
    /// before gives what it gave then.
    fn expected(&self, rate: Option<u32>) -> Option<u32> {
        match &self.output {
            Some(out) if rate.is_none() || rate == self.asked => Some(out.rate),
            _ => rate,
        }
    }

    fn send(&mut self, cmd: MixCmd) {
        if let Some(out) = &mut self.output {
            out.send(cmd);
        }
    }

    /// A new deck for `req`, beginning `start_at` seconds in, and its slot for the mixer. With
    /// `rate` it decodes at that rate; without, the engine picks it once the stream is known.
    fn deck(&mut self, req: Request, start_at: f64, rate: Option<u32>) -> (Deck, Slot) {
        self.next_id += 1;
        let id = self.next_id;
        let ring_rate = self.output.as_ref().map_or(0, |o| o.rate).max(RING_RATE);
        let (producer, consumer) = rtrb::RingBuffer::new(ring_rate as usize * 2);
        let out_rate = Arc::new(AtomicU32::new(rate.unwrap_or(0)));
        let feed = Feed::start(req.source.clone(), req.codec.clone(), start_at, f64::from(req.track.duration), out_rate.clone(), producer);
        let played = Arc::new(AtomicU64::new(0));
        let slot = Slot::new(id, consumer, played.clone(), feed.status.clone(), self.level(req.loudness));
        let deck = Deck { id, req, feed, played, announce: None, begin: start_at, out_rate, held: None };
        (deck, slot)
    }

    /// Play `req` (it starts once its stream is known, see `settle`).
    fn load(&mut self, req: Request, play: bool, start_at: f64) {
        self.clear();
        let (mut deck, slot) = self.deck(req, start_at.max(0.0), None);
        deck.announce = Some((false, 0.0, play));
        deck.held = Some(slot);
        self.paused = !play;
        self.cur = Some(deck);
    }

    fn preload(&mut self, req: Request) {
        self.unqueue();
        let (mut deck, slot) = self.deck(req, 0.0, None);
        deck.held = Some(slot);
        self.next = Some(deck);
    }

    fn unqueue(&mut self) {
        if let Some(next) = self.next.take() {
            if next.held.is_none() {
                self.send(MixCmd::Unqueue);
            }
        }
        self.planned = false;
    }

    /// Stop every deck (the device stays open).
    fn clear(&mut self) {
        self.send(MixCmd::Clear);
        // a planned start belongs to the song that goes
        self.start_at = None;
        self.cur = None;
        self.next = None;
        self.fading.clear();
        self.planned = false;
    }

    fn release_output(&mut self) {
        self.clear();
        self.output = None;
        self.asked = None;
        self.eq.clear_meters();
    }

    fn seek(&mut self, pos: f64, ev: &Events) {
        let Some(cur) = self.cur.take() else { return };
        let playing = !self.paused;
        let started = cur.announce.is_none();
        // a deck the mixer has keeps the output's rate; one still waiting gets its rate like any
        let rate = if cur.held.is_none() { self.output.as_ref().map(|o| o.rate) } else { None };
        let (mut deck, slot) = self.deck(cur.req.clone(), pos.max(0.0), rate);
        // a seek before the track was announced still announces it
        deck.announce = cur.announce;
        if !started {
            deck.announce.get_or_insert((false, 0.0, playing));
        }
        if rate.is_some() {
            self.send(MixCmd::Start(slot));
        } else {
            deck.held = Some(slot);
        }
        self.fading.clear();
        self.cur = Some(deck);
        self.planned = false;
        ev.send(AudioEv::Progress { position: pos, duration: cur.duration() });
    }

    /// Decks whose stream has become known get their rate: the current one, waiting to start,
    /// starts (on an output opened again for its rate if need be); the next one goes to the mixer,
    /// or waits for the current one to end if it plays at another rate.
    fn settle(&mut self, ev: &Events) {
        self.start_current(ev);
        self.queue_next();
    }

    fn start_current(&mut self, ev: &Events) {
        let Some((ready, decided)) = self.cur.as_ref().filter(|c| c.held.is_some()).and_then(|c| Some((c.feed.status.ready()?, c.out_rate.load(Ordering::Acquire)))) else {
            return;
        };
        let want = if decided > 0 { Some(decided) } else { self.rates.for_song(ready.rate, &self.device_name) };
        let rate = match self.output_at(want) {
            Ok(rate) => rate,
            Err(e) => {
                let e = crate::http::describe(&e);
                log::warn!("playback failed: {e}");
                self.cur = None;
                ev.send(AudioEv::Error(format!("Playback failed: {e}")));
                return;
            }
        };
        let paused = self.paused;
        if decided > 0 && decided != rate {
            // decoded for a rate the device did not take: again from where it began, at its rate
            let Some(old) = self.cur.take() else { return };
            let (mut deck, slot) = self.deck(old.req.clone(), old.begin, Some(rate));
            deck.announce = old.announce;
            self.cur = Some(deck);
            self.send(MixCmd::Pause(paused));
            self.send(MixCmd::Start(slot));
            return;
        }
        let Some(slot) = self.cur.as_mut().and_then(|c| {
            c.out_rate.store(rate, Ordering::Release);
            c.held.take()
        }) else {
            return;
        };
        self.send(MixCmd::Pause(paused));
        self.send(MixCmd::Start(slot));
        if let Some(at) = self.start_at.take() {
            self.resume_at(at, rate);
        }
    }

    /// Play from `pos` so that it is heard at `at`.
    fn start_at(&mut self, at: Instant, pos: f64, ev: &Events) {
        let Some(cur) = &self.cur else { return };
        let rate = self.output.as_ref().map(|o| o.rate).filter(|_| cur.held.is_none());
        let deck = rate.map(|r| cur.position(r));
        self.paused = true;
        self.send(MixCmd::Pause(true));
        // a deck a few ms off starts that much later or sooner instead: a seek costs a moment
        let shifted = deck.and_then(|d| shifted_start(d, pos, at, Instant::now()));
        if shifted.is_none() {
            self.seek(pos, ev);
        }
        let at = shifted.unwrap_or(at);
        match self.output.as_ref().map(|o| o.rate).filter(|_| self.cur.as_ref().is_some_and(|c| c.held.is_none())) {
            Some(rate) => self.resume_at(at, rate),
            // the deck is not in the mixer yet: it starts this way once it is (see start_current)
            None => self.start_at = Some(at),
        }
        ev.send(AudioEv::Paused(false));
    }

    fn resume_at(&mut self, at: Instant, rate: u32) {
        let Some(snap) = self.output.as_ref().map(|o| o.clock.read()) else { return };
        if snap.latency_ns == 0 && snap.at_ns > 0 {
            log::debug!("the output reports no latency, a buffer's length stands in");
        }
        let frame = target_frame(snap, output::epoch(), at, rate, Instant::now());
        self.paused = false;
        self.send(MixCmd::ResumeAt(frame));
    }

    fn queue_next(&mut self) {
        // decided against the output the current deck plays on
        if self.cur.as_ref().is_none_or(|c| c.held.is_some()) {
            return;
        }
        let Some(out_rate) = self.output.as_ref().map(|o| o.rate) else { return };
        let Some(song_rate) = self.next.as_ref().filter(|n| n.out_rate.load(Ordering::Acquire) == 0).and_then(|n| n.feed.status.ready()).map(|r| r.rate) else {
            return;
        };
        let wanted = self.rates.for_song(song_rate, &self.device_name);
        let want = self.expected(wanted).unwrap_or(out_rate);
        // a crossfade mixes both songs, so they share the rate; without one the output is opened
        // again for the next song once the current one has ended
        let rate = if self.transition.mode == transition::TransitionMode::Off { want } else { out_rate };
        let Some(slot) = self.next.as_mut().and_then(|n| {
            n.out_rate.store(rate, Ordering::Release);
            if rate == out_rate { n.held.take() } else { None }
        }) else {
            return;
        };
        self.send(MixCmd::Queue(slot));
    }

    /// Called every few milliseconds: decoder news, the mixer's events, transitions, progress.
    fn tick(&mut self, ev: &Events) {
        if self.output.as_ref().is_some_and(|o| o.broken.load(Ordering::Relaxed)) {
            log::warn!("audio output stopped responding");
            self.release_output();
            ev.send(AudioEv::OutputFailed);
            return;
        }
        let mut events = Vec::new();
        if let Some(out) = &mut self.output {
            while let Ok(e) = out.events.pop() {
                events.push(e);
            }
        }
        for e in events {
            match e {
                MixEv::Done(slot) => {
                    // the mixer is done with it: its decoder can go
                    self.fading.retain(|d| d.id != slot.id);
                }
                MixEv::Switched { id, fade } => {
                    if self.next.as_ref().is_some_and(|n| n.id == id) {
                        let fade_secs = if fade { transition::plan(self.transition, self.cur.as_ref().map_or(0.0, Deck::duration)).fade } else { 0.0 };
                        if let Some(old) = self.cur.take() {
                            if fade {
                                self.fading.push(old);
                            }
                        }
                        let mut next = self.next.take();
                        if let Some(n) = &mut next {
                            n.announce = Some((true, fade_secs, true));
                        }
                        self.cur = next;
                        self.planned = false;
                    }
                }
                MixEv::Ended { id } => {
                    if self.cur.as_ref().is_some_and(|c| c.id == id) {
                        match self.next.take() {
                            // the next song was not given to the mixer (another rate, or not
                            // known yet): it starts as the current one, see `settle`
                            Some(mut next) if next.held.is_some() => {
                                next.announce = Some((true, 0.0, true));
                                self.paused = false;
                                self.planned = false;
                                self.cur = Some(next);
                            }
                            next => {
                                self.next = next;
                                self.cur = None;
                                ev.send(AudioEv::Ended);
                            }
                        }
                    }
                }
            }
        }

        // the next deck failed before it was needed
        if let Some(failed) = self.next.as_ref().filter(|n| n.feed.status.failed().is_some()).map(|n| n.req.track.id) {
            self.unqueue();
            ev.send(AudioEv::PreloadFailed { track_id: failed });
        }
        self.settle(ev);
        let Some(cur) = &mut self.cur else { return };

        if let Some(e) = cur.feed.status.failed() {
            let announced = cur.announce.is_none();
            // the next song, taken over by the engine itself (see `MixEv::Ended`)
            let followed = matches!(cur.announce, Some((true, ..)));
            self.cur = None;
            self.send(MixCmd::Clear);
            self.next = None;
            ev.send(AudioEv::Error(format!("Playback failed: {e}")));
            if announced || followed {
                // it broke off in the middle, or the song before has ended: the app goes on
                ev.send(AudioEv::Ended);
            }
            return;
        }
        // still waiting for its stream
        if cur.held.is_some() {
            return;
        }
        let Some((rate, out_format)) = self.output.as_ref().map(|o| (o.rate, o.format.to_string())) else { return };
        if let (Some((auto, fade, playing)), Some(ready)) = (cur.announce, cur.feed.status.ready()) {
            cur.announce = None;
            ev.send(AudioEv::Started {
                track: cur.req.track.clone(),
                duration: ready.duration,
                quality: cur.req.quality.clone(),
                auto,
                fade,
                playing,
                start: if auto { 0.0 } else { ready.start },
                codec: cur.req.codec.clone(),
                rate: ready.rate,
                channels: ready.channels,
                bits: ready.bits,
                loudness: cur.req.loudness,
                out_rate: rate,
                out_format,
            });
        }

        // a crossfade is planned once both ends are known (and the next deck is in the mixer)
        if !self.planned && self.transition.mode != transition::TransitionMode::Off {
            if let (Some(ready), Some(_)) = (cur.feed.status.ready(), self.next.as_ref().filter(|n| n.held.is_none())) {
                let plan = transition::plan(self.transition, ready.duration);
                if plan.fade > 0.0 {
                    let at = ((plan.start_at - ready.start).max(0.0) * f64::from(rate)) as u64;
                    let frames = (f64::from(plan.fade) * f64::from(rate)) as u32;
                    self.planned = true;
                    self.send(MixCmd::Crossfade { at, frames });
                }
            }
        }

        if !self.paused && self.last_progress.elapsed() >= Duration::from_millis(200) {
            if let Some(cur) = &self.cur {
                if cur.announce.is_none() {
                    self.last_progress = Instant::now();
                    // the position and the clock of the same buffer
                    let (position, snap) = match &self.output {
                        Some(o) => {
                            let (p, s) = o.clock.read_with(|| cur.position(rate));
                            (p, Some(s))
                        }
                        None => (cur.position(rate), None),
                    };
                    ev.send(AudioEv::Progress { position, duration: cur.duration() });
                    if let Some(audible_at) = snap.and_then(|s| heard_at(s, output::epoch(), rate)) {
                        ev.send(AudioEv::Timing { position, audible_at });
                    }
                }
            }
        }
        if self.paused && self.last_buffered.elapsed() >= Duration::from_millis(100) {
            // (after its Started: the app takes a buffer only for the song it knows is there)
            if let Some(cur) = self.cur.as_ref().filter(|c| c.announce.is_none()) {
                let deck_rate = cur.out_rate.load(Ordering::Acquire);
                if deck_rate > 0 {
                    self.last_buffered = Instant::now();
                    #[allow(clippy::cast_precision_loss, reason = "a ring holds a few hundred thousand frames")]
                    let secs = cur.feed.status.filled() as f64 / f64::from(deck_rate);
                    let now = (cur.id, secs, cur.feed.status.finished());
                    // a full (or stalled) buffer says nothing: a long pause stays quiet
                    if buffer_news(self.told_buffer, now) {
                        self.told_buffer = Some(now);
                        ev.send(AudioEv::Buffered { track_id: cur.req.track.id, secs, complete: now.2 });
                    }
                }
            }
        }
    }

    fn active(&self) -> bool {
        self.cur.is_some() || self.next.is_some() || !self.fading.is_empty()
    }
}

fn audio_thread(rx: &Receiver<AudioCmd>, ev: &Events, volume: f32, device: String, eq: Arc<EqShared>, transition: Transition, normalize: Normalize) {
    let mut engine = Engine::new(volume, device, eq, transition, normalize);
    loop {
        // tick often while something plays, so transitions and progress are on time
        let wait = if engine.active() { 25 } else { 250 };
        match rx.recv_timeout(Duration::from_millis(wait)) {
            Ok(cmd) => handle(cmd, &mut engine, ev),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        engine.tick(ev);
    }
}

fn handle(cmd: AudioCmd, engine: &mut Engine, ev: &Events) {
    match cmd {
        AudioCmd::Load { source, codec, track, play, quality, start_at, loudness } => engine.load(Request { source, codec, track, quality, loudness }, play, start_at),
        AudioCmd::Preload { source, codec, track, quality, loudness } => engine.preload(Request { source, codec, track, quality, loudness }),
        AudioCmd::SetNormalize(mode) => {
            engine.normalize = mode;
            let normalize = engine.normalize;
            let mut levels = Vec::new();
            for deck in engine.cur.iter_mut().chain(engine.next.iter_mut()).chain(engine.fading.iter_mut()) {
                let level = deck.req.loudness.map_or(1.0, |l| l.factor(normalize));
                // a slot the mixer does not have yet takes it along
                match &mut deck.held {
                    Some(slot) => slot.level = level,
                    None => levels.push((deck.id, level)),
                }
            }
            for (id, level) in levels {
                engine.send(MixCmd::Level { id, level });
            }
        }
        AudioCmd::ClearPreload => engine.unqueue(),
        AudioCmd::SetTransition(t) => {
            engine.transition = t;
            if engine.planned {
                // a crossfade already planned is taken back; the next tick plans the new one
                engine.send(MixCmd::Crossfade { at: u64::MAX, frames: 0 });
                engine.planned = false;
            }
        }
        AudioCmd::Pause => {
            engine.start_at = None;
            if engine.cur.is_some() {
                engine.paused = true;
                engine.send(MixCmd::Pause(true));
                ev.send(AudioEv::Paused(true));
            }
        }
        AudioCmd::Toggle => {
            engine.start_at = None;
            if engine.cur.is_some() {
                engine.paused = !engine.paused;
                let paused = engine.paused;
                engine.send(MixCmd::Pause(paused));
                ev.send(AudioEv::Paused(paused));
            }
        }
        AudioCmd::Halt => engine.clear(),
        AudioCmd::Stop => engine.release_output(),
        AudioCmd::Seek(pos) => {
            engine.start_at = None;
            engine.seek(pos, ev);
        }
        AudioCmd::StartAt { at, pos } => engine.start_at(at, pos, ev),
        AudioCmd::SetVolume(v) => {
            engine.volume = v;
            if let Some(out) = &engine.output {
                out.volume.store(v.to_bits(), Ordering::Relaxed);
            }
        }
        AudioCmd::ListDevices => ev.send(AudioEv::Devices(list_devices())),
        AudioCmd::SetDevice(name) => {
            engine.device_name = name;
            engine.release_output();
        }
    }
}

/// Move our output stream to the PipeWire/PulseAudio sink `sink`. The stream opens on the
/// default device; until it is moved (or a moment has passed), the mixer plays nothing, so no
/// sound comes out of the wrong speakers. Programs are started with their arguments one by one.
#[cfg(target_os = "linux")]
fn route(sink: String, out: &Output) {
    out.gate.store(false, Ordering::Relaxed);
    let gate = out.gate.clone();
    let spawned = std::thread::Builder::new().name("oxytide-route".into()).spawn(move || {
        let pid = std::process::id().to_string();
        let deadline = Instant::now() + Duration::from_millis(1500);
        let mut moved = false;
        while !moved && Instant::now() < deadline {
            if let Some(index) = our_sink_input(&pid) {
                moved = std::process::Command::new("pactl")
                    .args(["move-sink-input", &index, &sink])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
            }
            if !moved {
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        if !moved {
            log::warn!("could not move the audio to {sink}; it plays on the default device");
        }
        gate.store(true, Ordering::Relaxed);
    });
    if spawned.is_err() {
        out.gate.store(true, Ordering::Relaxed);
    }
}

/// The index of this process's playback stream, as `pactl` lists it. Through `PipeWire`'s ALSA
/// plugin the process id is on the stream's client, under `PulseAudio` on the stream itself.
#[cfg(target_os = "linux")]
fn our_sink_input(pid: &str) -> Option<String> {
    let list = |what: &str| -> Option<Vec<serde_json::Value>> {
        let out = std::process::Command::new("pactl").args(["-f", "json", "list", what]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
        serde_json::from_slice(&out.stdout).ok()
    };
    let ours = |v: &serde_json::Value| v.get("properties").and_then(|p| p.get("application.process.id")).and_then(serde_json::Value::as_str) == Some(pid);
    // pactl writes some numbers as strings
    let number = |v: &serde_json::Value| v.as_u64().or_else(|| v.as_str()?.parse().ok());
    let clients: Vec<u64> = list("clients")?.iter().filter(|c| ours(c)).filter_map(|c| c.get("index").and_then(number)).collect();
    list("sink-inputs")?
        .iter()
        .filter(|input| ours(input) || input.get("client").and_then(number).is_some_and(|c| clients.contains(&c)))
        // the newest stream is the one just opened
        .filter_map(|input| input.get("index").and_then(number))
        .max()
        .map(|i| i.to_string())
}

/// An output the user can pick: `id` is stored in the settings, `label` is shown.
#[derive(Clone, Debug)]
pub struct OutputDevice {
    pub id: String,
    pub label: String,
}

const CPAL_PREFIX: &str = "cpal:";

/// Output devices with their real names. On PipeWire/PulseAudio systems these are
/// the sinks ("`GoXLRMini` Music", …); otherwise the raw cpal devices are listed.
fn list_devices() -> Vec<OutputDevice> {
    let sinks = list_sinks();
    if !sinks.is_empty() {
        return sinks;
    }
    let host = cpal::default_host();
    let mut seen = std::collections::HashSet::new();
    host.output_devices()
        .map_or_default(|devices| {
            devices
                .filter_map(|d| d.description().ok())
                .filter(|desc| seen.insert(desc.to_string()))
                .map(|desc| OutputDevice {
                    id: format!("{CPAL_PREFIX}{desc}"),
                    label: device_label(&desc),
                })
                .collect()
        })
}

/// The name Windows shows for the device ("Music (`GoXLR` Mini)"), without the
/// type and interface suffixes cpal appends ("[Virtual] via Line").
fn device_label(desc: &cpal::DeviceDescription) -> String {
    let name = desc.name().to_string();
    desc.extended()
        .iter()
        .find(|line| line.starts_with(&name) || line.contains(&name))
        .cloned()
        .unwrap_or(name)
}

fn list_sinks() -> Vec<OutputDevice> {
    let Ok(out) = std::process::Command::new("pactl")
        .args(["-f", "json", "list", "sinks"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return Vec::new();
    };
    value
        .as_array()
        .map_or_default(|sinks| {
            sinks
                .iter()
                .filter_map(|sink| {
                    let id = sink.get("name")?.as_str()?.to_string();
                    let label = sink
                        .get("description")
                        .and_then(|d| d.as_str())
                        .filter(|d| !d.is_empty())
                        .unwrap_or(&id)
                        .to_string();
                    Some(OutputDevice { id, label })
                })
                .collect()
        })
}


#[cfg(test)]
mod loudness_tests {
    use super::{Loudness, Normalize};

    #[test]
    fn the_gain_is_applied_but_never_past_the_peak() {
        let quiet_down = Loudness { gain_db: -6.0, peak: 1.0, album: None }.factor(Normalize::Track);
        assert!((quiet_down - 0.501).abs() < 0.01, "{quiet_down}");
        // +6 dB would clip a song whose peak is already at 0.9: it stops at 1/0.9
        let boost = Loudness { gain_db: 6.0, peak: 0.9, album: None }.factor(Normalize::Track);
        assert!((boost - 1.0 / 0.9).abs() < 0.001, "{boost}");
        assert!(Loudness { gain_db: 40.0, peak: 0.01, album: None }.factor(Normalize::Track) <= 4.0);
    }

    #[test]
    fn by_album_the_album_gain_counts_and_songs_without_one_keep_theirs() {
        let song = Loudness { gain_db: -9.0, peak: 1.0, album: Some((-6.0, 1.0)) };
        assert!((song.factor(Normalize::Album) - 0.501).abs() < 0.01);
        assert!((song.factor(Normalize::Track) - 0.355).abs() < 0.01);
        assert!((song.factor(Normalize::Off) - 1.0).abs() < f32::EPSILON);
        let alone = Loudness { album: None, ..song };
        assert!((alone.factor(Normalize::Album) - alone.factor(Normalize::Track)).abs() < f32::EPSILON);
    }
}

#[test]
fn startup_leaves_audio_devices_alone() {
    let (tx, rx) = mpsc::channel();
    let (events, received) = mpsc::channel();
    // An immediate shutdown runs startup synchronously without a timer or a sound server.
    drop(tx);
    let transition = Transition { mode: transition::TransitionMode::Off, seconds: 0.0 };
    audio_thread(&rx, &Events(events), 1.0, String::new(), EqShared::new(crate::eq::EqSettings::default()), transition, Normalize::Off);
    assert!(received.try_iter().next().is_none());
}

/// The latency of an output reading: as reported, or a buffer's length if nothing was (ns).
fn latency_ns(snap: ClockSnap, rate: u32) -> u64 {
    if snap.latency_ns > 0 {
        snap.latency_ns
    } else {
        snap.buffer.saturating_mul(1_000_000_000) / u64::from(rate.max(1))
    }
}

fn frames_in(d: Duration, rate: u32) -> u64 {
    u64::try_from(d.as_nanos() * u128::from(rate) / 1_000_000_000).unwrap_or(u64::MAX)
}

/// The output frame that is heard at `at`; a moment already past is the next frame.
fn target_frame(snap: ClockSnap, epoch: Instant, at: Instant, rate: u32, now: Instant) -> u64 {
    if snap.at_ns == 0 {
        // no callback yet: the first one comes about now
        return frames_in(at.saturating_duration_since(now), rate);
    }
    let first_heard = epoch + Duration::from_nanos(snap.at_ns + latency_ns(snap, rate));
    snap.frames + frames_in(at.saturating_duration_since(first_heard), rate)
}

/// Whether the buffer of a waiting deck changed enough to be told.
fn buffer_news(told: Option<(u64, f64, bool)>, now: (u64, f64, bool)) -> bool {
    told.is_none_or(|(id, secs, complete)| id != now.0 || complete != now.2 || (secs - now.1).abs() >= 0.05)
}

/// The start that has a deck standing at `deck` (s) heard at the spot `pos` would have been at
/// `at`: `None` if it is too far off for that, or too soon to start any sooner.
fn shifted_start(deck: f64, pos: f64, at: Instant, now: Instant) -> Option<Instant> {
    const MOST: f64 = 0.020;
    const LEAD: Duration = Duration::from_millis(100);
    let off = deck - pos;
    if !off.is_finite() || off.abs() > MOST {
        return None;
    }
    let by = Duration::from_secs_f64(off.abs());
    if off >= 0.0 {
        Some(at + by)
    } else {
        at.checked_sub(by).filter(|t| *t >= now + LEAD)
    }
}

/// When the end of the last callback's buffer (where a deck's position stands) is heard.
fn heard_at(snap: ClockSnap, epoch: Instant, rate: u32) -> Option<Instant> {
    if snap.at_ns == 0 {
        return None;
    }
    let buffer_ns = snap.buffer.saturating_mul(1_000_000_000) / u64::from(rate.max(1));
    Some(epoch + Duration::from_nanos(snap.at_ns + latency_ns(snap, rate) + buffer_ns))
}

#[cfg(test)]
mod start_tests {
    use super::*;
    use crate::audio::output::ClockSnap;

    #[test]
    fn start_at_converts_instants_to_frames() {
        let epoch = Instant::now();
        let snap = ClockSnap { frames: 48_000, at_ns: 1_000_000_000, latency_ns: 20_000_000, buffer: 960 };
        let at = epoch + Duration::from_millis(1520);
        assert_eq!(target_frame(snap, epoch, at, 48_000, Instant::now()), 48_000 + 24_000);
    }

    #[test]
    fn timing_without_timestamps_falls_back() {
        let epoch = Instant::now();
        // no latency reported: a buffer's worth (960 frames = 20 ms) stands in
        let snap = ClockSnap { frames: 48_000, at_ns: 1_000_000_000, latency_ns: 0, buffer: 960 };
        let at = epoch + Duration::from_millis(1520);
        assert_eq!(target_frame(snap, epoch, at, 48_000, Instant::now()), 48_000 + 24_000);
    }

    #[test]
    fn a_start_in_the_past_is_now() {
        let epoch = Instant::now();
        let snap = ClockSnap { frames: 48_000, at_ns: 1_000_000_000, latency_ns: 20_000_000, buffer: 960 };
        assert_eq!(target_frame(snap, epoch, epoch, 48_000, Instant::now()), 48_000);
    }

    #[test]
    fn before_the_first_callback_the_start_counts_from_now() {
        let now = Instant::now();
        let snap = ClockSnap::default();
        let at = now + Duration::from_millis(500);
        assert_eq!(target_frame(snap, now, at, 48_000, now), 24_000);
    }

    #[test]
    fn a_deck_a_little_off_moves_the_start_instead() {
        let now = Instant::now();
        let at = now + Duration::from_millis(500);
        // 10 ms ahead: the start waits those 10 ms, and the room's spot is heard at `at`
        assert_eq!(shifted_start(10.010, 10.0, at, now), Some(at + Duration::from_millis(10)));
        // 10 ms behind: it starts 10 ms sooner
        assert_eq!(shifted_start(9.990, 10.0, at, now), at.checked_sub(Duration::from_millis(10)));
        // too far off, or too soon to move it sooner: seek
        assert_eq!(shifted_start(10.5, 10.0, at, now), None);
        assert_eq!(shifted_start(9.990, 10.0, now + Duration::from_millis(30), now), None);
    }

    #[test]
    fn a_buffer_is_told_only_when_it_changed() {
        assert!(buffer_news(None, (1, 0.0, false)));
        assert!(!buffer_news(Some((1, 2.0, false)), (1, 2.0, false)), "a full or stalled buffer says nothing");
        assert!(!buffer_news(Some((1, 2.0, false)), (1, 2.01, false)));
        assert!(buffer_news(Some((1, 2.0, false)), (1, 2.1, false)));
        assert!(buffer_news(Some((1, 2.0, false)), (1, 2.0, true)));
        assert!(buffer_news(Some((1, 2.0, false)), (2, 2.0, false)));
    }

    #[test]
    fn heard_positions_are_dated() {
        let epoch = Instant::now();
        // the deck is 10 s in at the end of the last callback's buffer
        let snap = ClockSnap { frames: 48_000, at_ns: 1_000_000_000, latency_ns: 20_000_000, buffer: 960 };
        assert_eq!(heard_at(snap, epoch, 48_000), Some(epoch + Duration::from_millis(1040)));
        assert_eq!(heard_at(ClockSnap::default(), epoch, 48_000), None);
    }
}

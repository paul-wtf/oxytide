//! Audio playback engine.
//!
//! A track plays on a "deck": its stream is downloaded in a small window (`stream`), decoded on a
//! thread of its own into a ring buffer about a second long (`decode`), and mixed by the output
//! callback (`output`). Playback starts with the first decoded frames instead of the whole file,
//! the next track is prepared on its own deck while the current one plays, and a seek starts a new
//! deck at that point. This thread drives all of it from the UI's commands.

mod decode;
mod output;
mod stream;

use std::sync::atomic::{AtomicU64, Ordering};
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
use output::{MixCmd, MixEv, Output, Slot};

/// How loud a song is mastered (from TIDAL), for volume normalization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loudness {
    /// `ReplayGain`: how much to change the level so songs sound equally loud (dB).
    pub gain_db: f32,
    /// The loudest sample (1.0 = full scale); the gain never pushes it past that.
    pub peak: f32,
}

impl Loudness {
    pub fn from_stream(info: &crate::model::StreamInfo) -> Option<Self> {
        let gain_db = info.replay_gain.filter(|g| g.is_finite())?;
        let peak = info.peak.filter(|p| p.is_finite() && *p > 0.0).unwrap_or(1.0);
        Some(Self { gain_db, peak })
    }

    /// The factor for the volume: the gain, limited so the peak does not clip.
    pub fn factor(self) -> f32 {
        let gain = 10f32.powf(self.gain_db.clamp(-24.0, 12.0) / 20.0);
        let ceiling = if self.peak > 0.0 { 1.0 / self.peak } else { 1.0 };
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
    /// Make all songs about equally loud (`ReplayGain`), or play them as mastered.
    SetNormalize(bool),
    ClearPreload,
    /// Silence whatever plays right now (a skip is under way) without closing the device.
    Halt,
    SetTransition(Transition),
    Pause,
    Toggle,
    Stop,
    Seek(f64),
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
        /// The stream's sample rate and channels.
        rate: u32,
        channels: u16,
    },
    Progress {
        position: f64,
        duration: f64,
    },
    Paused(bool),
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
    pub fn spawn(volume: f32, device: String, eq: Arc<EqShared>, transition: Transition, normalize: bool) -> Self {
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
        let quiet = matches!(ev, AudioEv::Progress { .. });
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

struct Engine {
    output: Option<Output>,
    device_name: String,
    volume: f32,
    normalize: bool,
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
}

impl Engine {
    fn new(volume: f32, device_name: String, eq: Arc<EqShared>, transition: Transition, normalize: bool) -> Self {
        Self {
            output: None,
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
        }
    }

    fn level(&self, loudness: Option<Loudness>) -> f32 {
        if self.normalize { loudness.map_or(1.0, Loudness::factor) } else { 1.0 }
    }

    /// Open the output device on first use.
    fn ensure_output(&mut self) -> Result<u32> {
        if let Some(out) = &self.output {
            return Ok(out.rate);
        }
        let device = output::device(&self.device_name)?;
        let out = Output::open(&device, self.volume, &self.eq)?;
        #[cfg(target_os = "linux")]
        if !self.device_name.is_empty() && !self.device_name.starts_with(CPAL_PREFIX) {
            route(self.device_name.clone(), &out);
        }
        let rate = out.rate;
        self.output = Some(out);
        Ok(rate)
    }

    fn send(&mut self, cmd: MixCmd) {
        if let Some(out) = &mut self.output {
            out.send(cmd);
        }
    }

    /// A new deck for `source`, beginning `start_at` seconds in; its slot goes to the mixer.
    fn deck(&mut self, req: Request, start_at: f64) -> Result<(Deck, Slot)> {
        let rate = self.ensure_output()?;
        self.next_id += 1;
        let id = self.next_id;
        // about a second of stereo
        let (producer, consumer) = rtrb::RingBuffer::new(rate as usize * 2);
        let feed = Feed::start(req.source.clone(), req.codec.clone(), start_at, f64::from(req.track.duration), rate, producer);
        let played = Arc::new(AtomicU64::new(0));
        let slot = Slot::new(id, consumer, played.clone(), feed.status.clone(), self.level(req.loudness));
        let deck = Deck { id, req, feed, played, announce: None, begin: start_at };
        Ok((deck, slot))
    }

    fn load(&mut self, req: Request, play: bool, start_at: f64, ev: &Events) {
        self.clear();
        match self.deck(req, start_at.max(0.0)) {
            Ok((mut deck, slot)) => {
                deck.announce = Some((false, 0.0, play));
                self.paused = !play;
                self.send(MixCmd::Pause(!play));
                self.send(MixCmd::Start(slot));
                self.cur = Some(deck);
            }
            Err(e) => {
                let e = crate::http::describe(&e);
                log::warn!("playback failed: {e}");
                ev.send(AudioEv::Error(format!("Playback failed: {e}")));
            }
        }
    }

    fn preload(&mut self, req: Request, ev: &Events) {
        let track_id = req.track.id;
        self.unqueue();
        match self.deck(req, 0.0) {
            Ok((deck, slot)) => {
                self.send(MixCmd::Queue(slot));
                self.next = Some(deck);
            }
            Err(e) => {
                log::warn!("preload failed: {}", crate::http::describe(&e));
                ev.send(AudioEv::PreloadFailed { track_id });
            }
        }
    }

    fn unqueue(&mut self) {
        if self.next.take().is_some() {
            self.send(MixCmd::Unqueue);
        }
        self.planned = false;
    }

    /// Stop every deck (the device stays open).
    fn clear(&mut self) {
        self.send(MixCmd::Clear);
        self.cur = None;
        self.next = None;
        self.fading.clear();
        self.planned = false;
    }

    fn release_output(&mut self) {
        self.clear();
        self.output = None;
        self.eq.clear_meters();
    }

    fn seek(&mut self, pos: f64, ev: &Events) {
        let Some(cur) = self.cur.take() else { return };
        let playing = !self.paused;
        let started = cur.announce.is_none();
        match self.deck(cur.req.clone(), pos.max(0.0)) {
            Ok((mut deck, slot)) => {
                // a seek before the track was announced still announces it
                deck.announce = cur.announce;
                if !started {
                    deck.announce.get_or_insert((false, 0.0, playing));
                }
                self.send(MixCmd::Start(slot));
                self.fading.clear();
                self.cur = Some(deck);
                self.planned = false;
                ev.send(AudioEv::Progress { position: pos, duration: cur.duration() });
            }
            Err(e) => {
                log::warn!("seek failed: {}", crate::http::describe(&e));
                self.cur = Some(cur);
            }
        }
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
                        self.cur = None;
                        ev.send(AudioEv::Ended);
                    }
                }
            }
        }

        // the next deck failed before it was needed
        if let Some(failed) = self.next.as_ref().filter(|n| n.feed.status.failed().is_some()).map(|n| n.req.track.id) {
            self.unqueue();
            ev.send(AudioEv::PreloadFailed { track_id: failed });
        }
        let Some(rate) = self.output.as_ref().map(|o| o.rate) else { return };
        let Some(cur) = &mut self.cur else { return };

        if let Some(e) = cur.feed.status.failed() {
            let announced = cur.announce.is_none();
            self.cur = None;
            self.send(MixCmd::Clear);
            self.next = None;
            ev.send(AudioEv::Error(format!("Playback failed: {e}")));
            if announced {
                // it broke off in the middle: the app goes on with the next one
                ev.send(AudioEv::Ended);
            }
            return;
        }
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
                rate: ready.rate,
                channels: ready.channels,
            });
        }

        // a crossfade is planned once both ends are known
        if !self.planned && self.transition.mode != transition::TransitionMode::Off {
            if let (Some(ready), Some(_)) = (cur.feed.status.ready(), self.next.as_ref()) {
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
                    ev.send(AudioEv::Progress { position: cur.position(rate), duration: cur.duration() });
                }
            }
        }
    }

    fn active(&self) -> bool {
        self.cur.is_some() || self.next.is_some() || !self.fading.is_empty()
    }
}

fn audio_thread(rx: &Receiver<AudioCmd>, ev: &Events, volume: f32, device: String, eq: Arc<EqShared>, transition: Transition, normalize: bool) {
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
        AudioCmd::Load { source, codec, track, play, quality, start_at, loudness } => engine.load(Request { source, codec, track, quality, loudness }, play, start_at, ev),
        AudioCmd::Preload { source, codec, track, quality, loudness } => engine.preload(Request { source, codec, track, quality, loudness }, ev),
        AudioCmd::SetNormalize(on) => {
            engine.normalize = on;
            let levels: Vec<(u64, f32)> = engine.cur.iter().chain(engine.next.iter()).chain(engine.fading.iter()).map(|d| (d.id, engine.level(d.req.loudness))).collect();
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
            if engine.cur.is_some() {
                engine.paused = true;
                engine.send(MixCmd::Pause(true));
                ev.send(AudioEv::Paused(true));
            }
        }
        AudioCmd::Toggle => {
            if engine.cur.is_some() {
                engine.paused = !engine.paused;
                let paused = engine.paused;
                engine.send(MixCmd::Pause(paused));
                ev.send(AudioEv::Paused(paused));
            }
        }
        AudioCmd::Halt => engine.clear(),
        AudioCmd::Stop => engine.release_output(),
        AudioCmd::Seek(pos) => engine.seek(pos, ev),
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
    use super::Loudness;

    #[test]
    fn the_gain_is_applied_but_never_past_the_peak() {
        let quiet_down = Loudness { gain_db: -6.0, peak: 1.0 }.factor();
        assert!((quiet_down - 0.501).abs() < 0.01, "{quiet_down}");
        // +6 dB would clip a song whose peak is already at 0.9: it stops at 1/0.9
        let boost = Loudness { gain_db: 6.0, peak: 0.9 }.factor();
        assert!((boost - 1.0 / 0.9).abs() < 0.001, "{boost}");
        assert!(Loudness { gain_db: 40.0, peak: 0.01 }.factor() <= 4.0);
    }
}

#[test]
fn startup_leaves_audio_devices_alone() {
    let (tx, rx) = mpsc::channel();
    let (events, received) = mpsc::channel();
    // An immediate shutdown runs startup synchronously without a timer or a sound server.
    drop(tx);
    let transition = Transition { mode: transition::TransitionMode::Off, seconds: 0.0 };
    audio_thread(&rx, &Events(events), 1.0, String::new(), EqShared::new(crate::eq::EqSettings::default()), transition, false);
    assert!(received.try_iter().next().is_none());
}

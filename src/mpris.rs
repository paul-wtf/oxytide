//! MPRIS: the player interface that Linux desktops read ("now playing" widgets, media keys).
//!
//! The position runs on by itself between updates, and jumps are announced with `Seeked`.
//! Widgets that ask for the position (Noctalia, KDE, playerctl) depend on both.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

use crate::system::{NowPlaying, SysEvent};

const PATH: &str = "/org/mpris/MediaPlayer2";
const BUS_NAME: &str = "org.mpris.MediaPlayer2.oxytide";
/// A new position this far from the expected one is a jump.
const JUMP: f64 = 0.5;

type Send = Arc<dyn Fn(SysEvent) + std::marker::Send + Sync>;

struct State {
    now: Option<NowPlaying>,
    /// Counts the tracks, so that each gets its own id.
    serial: u64,
    playing: bool,
    position: f64,
    at: Instant,
}

impl State {
    fn new() -> Self {
        Self { now: None, serial: 0, playing: false, position: 0.0, at: Instant::now() }
    }

    fn position_at(&self, now: Instant) -> f64 {
        let Some(track) = &self.now else { return 0.0 };
        let mut position = self.position;
        if self.playing {
            position += now.saturating_duration_since(self.at).as_secs_f64();
        }
        if track.duration > 0.0 {
            position = position.min(track.duration);
        }
        position.max(0.0)
    }

    fn set_track(&mut self, now: Option<NowPlaying>) {
        self.serial += 1;
        self.now = now;
        self.position = 0.0;
        self.at = Instant::now();
    }

    /// Returns whether this is a jump.
    fn set_playback(&mut self, playing: bool, position: f64, now: Instant) -> bool {
        let jump = self.now.is_some() && (position - self.position_at(now)).abs() > JUMP;
        self.playing = playing;
        self.position = position.max(0.0);
        self.at = now;
        jump
    }

    fn status(&self) -> &'static str {
        match (&self.now, self.playing) {
            (None, _) => "Stopped",
            (_, true) => "Playing",
            (_, false) => "Paused",
        }
    }

    fn track_id(&self) -> String {
        if self.now.is_some() {
            format!("/dev/oxytide/track/{}", self.serial)
        } else {
            "/org/mpris/MediaPlayer2/TrackList/NoTrack".into()
        }
    }

    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let mut values: Vec<(&str, Value<'static>)> = Vec::new();
        if let Ok(id) = ObjectPath::try_from(self.track_id()) {
            values.push(("mpris:trackid", Value::from(id)));
        }
        if let Some(now) = &self.now {
            if now.duration > 0.0 {
                values.push(("mpris:length", Value::from(micros(now.duration))));
            }
            for (key, text) in [("mpris:artUrl", &now.cover_url), ("xesam:title", &now.title), ("xesam:album", &now.album)] {
                if !text.is_empty() {
                    values.push((key, Value::from(text.clone())));
                }
            }
            if !now.artist.is_empty() {
                values.push(("xesam:artist", Value::from(vec![now.artist.clone()])));
            }
        }
        values
            .into_iter()
            .filter_map(|(key, value)| Some((key.to_string(), OwnedValue::try_from(value).ok()?)))
            .collect()
    }
}

fn micros(secs: f64) -> i64 {
    (secs * 1e6) as i64
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Root {
    send: Send,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
#[allow(clippy::unused_self, clippy::needless_pass_by_value, reason = "D-Bus methods are called on the object and get owned arguments")]
impl Root {
    fn raise(&self) {
        (self.send)(SysEvent::Show);
    }
    fn quit(&self) {
        (self.send)(SysEvent::Quit);
    }
    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn identity(&self) -> String {
        "Oxytide".into()
    }
    #[zbus(property)]
    fn desktop_entry(&self) -> String {
        "oxytide".into()
    }
    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }
    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Player {
    send: Send,
    state: Arc<Mutex<State>>,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
#[allow(clippy::unused_self, clippy::needless_pass_by_value, reason = "D-Bus methods are called on the object and get owned arguments")]
impl Player {
    fn next(&self) {
        (self.send)(SysEvent::Next);
    }
    fn previous(&self) {
        (self.send)(SysEvent::Previous);
    }
    fn pause(&self) {
        (self.send)(SysEvent::Pause);
    }
    fn play_pause(&self) {
        (self.send)(SysEvent::Toggle);
    }
    fn stop(&self) {
        (self.send)(SysEvent::Stop);
    }
    fn play(&self) {
        (self.send)(SysEvent::Play);
    }
    fn seek(&self, offset: i64) {
        (self.send)(SysEvent::SeekBy(offset as f64 / 1e6));
    }
    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        {
            let state = lock(&self.state);
            let length = state.now.as_ref().map_or(0.0, |n| n.duration);
            // meant for another track, or outside of this one
            if track_id.as_str() != state.track_id() || position < 0 || (length > 0.0 && position > micros(length)) {
                return;
            }
        }
        (self.send)(SysEvent::SeekTo(position as f64 / 1e6));
    }
    fn open_uri(&self, uri: String) {
        // links are opened through the desktop entry, not over MPRIS
        let _ = uri;
    }

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> String {
        lock(&self.state).status().into()
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        lock(&self.state).metadata()
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        micros(lock(&self.state).position_at(Instant::now()))
    }
    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn volume(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn set_volume(&self, volume: f64) {
        // the volume belongs to the app's own slider
        let _ = volume;
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        true
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn can_control(&self) -> bool {
        true
    }
}

enum Update {
    Track(Option<NowPlaying>),
    Playback(bool, f64),
}

/// The running MPRIS service; dropping it takes the player off the bus.
pub struct Mpris {
    updates: Option<UnboundedSender<Update>>,
    thread: Option<JoinHandle<()>>,
}

impl Mpris {
    pub fn start(send: impl Fn(SysEvent) + std::marker::Send + Sync + 'static) -> Option<Self> {
        let (tx, rx) = unbounded_channel();
        let send: Send = Arc::new(send);
        let thread = std::thread::Builder::new()
            .name("oxytide-mpris".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                if let Err(e) = runtime.block_on(serve(send, rx)) {
                    log::warn!("media controls unavailable: {e}");
                }
            })
            .ok()?;
        Some(Self { updates: Some(tx), thread: Some(thread) })
    }

    pub fn set_track(&self, now: Option<NowPlaying>) {
        self.update(Update::Track(now));
    }

    pub fn set_playback(&self, playing: bool, position: f64) {
        self.update(Update::Playback(playing, position));
    }

    fn update(&self, update: Update) {
        if let Some(tx) = &self.updates {
            let _ = tx.send(update);
        }
    }
}

impl Drop for Mpris {
    fn drop(&mut self) {
        self.updates = None;
        // the name has to be free again before the controls can be switched back on
        let until = Instant::now() + Duration::from_millis(300);
        while self.thread.as_ref().is_some_and(|t| !t.is_finished()) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

async fn serve(send: Send, mut updates: UnboundedReceiver<Update>) -> zbus::Result<()> {
    let state = Arc::new(Mutex::new(State::new()));
    let connection = zbus::connection::Builder::session()?
        .serve_at(PATH, Root { send: send.clone() })?
        .serve_at(PATH, Player { send, state: state.clone() })?
        .name(BUS_NAME)?
        .build()
        .await?;
    let player = connection.object_server().interface::<_, Player>(PATH).await?;
    let emitter = player.signal_emitter();
    while let Some(update) = updates.recv().await {
        match update {
            Update::Track(now) => {
                lock(&state).set_track(now);
                player.get().await.metadata_changed(emitter).await?;
            }
            Update::Playback(playing, position) => {
                let (jump, at) = {
                    let mut state = lock(&state);
                    let now = Instant::now();
                    (state.set_playback(playing, position, now), state.position_at(now))
                };
                player.get().await.playback_status_changed(emitter).await?;
                if jump {
                    Player::seeked(emitter, micros(at)).await?;
                }
            }
        }
    }
    connection.graceful_shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        let mut s = State::new();
        s.set_track(Some(NowPlaying { title: "T".into(), duration: 100.0, ..Default::default() }));
        s
    }

    #[test]
    fn the_position_runs_only_while_playing_and_stops_at_the_end() {
        let mut s = state();
        let t = Instant::now();
        s.set_playback(true, 10.0, t);
        assert_eq!(s.position_at(t + Duration::from_secs(5)), 15.0);
        assert_eq!(s.position_at(t + Duration::from_secs(500)), 100.0);
        s.set_playback(false, 15.0, t + Duration::from_secs(5));
        assert_eq!(s.position_at(t + Duration::from_secs(50)), 15.0);
    }

    #[test]
    fn only_a_jump_counts_as_one() {
        let mut s = state();
        let t = Instant::now();
        s.set_playback(true, 0.0, t);
        assert!(!s.set_playback(true, 5.1, t + Duration::from_secs(5)));
        assert!(s.set_playback(true, 40.0, t + Duration::from_secs(6)));
        assert!(s.set_playback(true, 0.0, t + Duration::from_secs(7)));
    }

    #[test]
    fn every_track_has_its_own_id() {
        let mut s = state();
        let first = s.track_id();
        s.set_track(Some(NowPlaying::default()));
        assert_ne!(first, s.track_id());
        assert!(s.metadata().contains_key("mpris:trackid"));
        s.set_track(None);
        assert_eq!(s.status(), "Stopped");
        assert!(s.track_id().ends_with("NoTrack"));
    }

    /// `dbus-run-session -- cargo test mpris::tests::live -- --ignored`, then look at it with `busctl`.
    #[test]
    #[ignore = "needs a D-Bus session"]
    fn live() {
        let m = Mpris::start(|e| eprintln!("{e:?}")).unwrap();
        m.set_track(Some(NowPlaying { title: "T".into(), artist: "A".into(), duration: 100.0, ..Default::default() }));
        m.set_playback(true, 10.0);
        std::thread::sleep(Duration::from_secs(4));
        m.set_playback(true, 50.0);
        std::thread::sleep(Duration::from_secs(4));
    }
}

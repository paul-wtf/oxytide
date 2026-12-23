//! Persisted user settings and session tokens.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::eq::EqSettings;
use crate::model::Track;
use crate::transition::{Transition, TransitionMode};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub access_token: String,
    pub refresh_token: String,
    pub user_id: Option<u64>,
    pub user_name: String,
    pub user_picture: String,
    pub country_code: String,

    pub volume: f32,
    pub output_device: String,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    /// When the queue runs out, TIDAL's radio of the last song keeps the music going.
    pub autoplay_radio: bool,
    pub discord: bool,
    /// Keep the song in Discord while it is paused (without the running clock).
    pub discord_when_paused: bool,
    /// The texts of the Discord status.
    pub discord_format: crate::presence::DiscordFormat,
    /// Media keys and the desktop's media controls (MPRIS / Windows SMTC).
    pub media_keys: bool,
    /// Tray icon.
    pub tray: bool,
    /// Handle `spotify:` and `tidal:` links (browsers offer to open them in oxytide).
    pub link_handler: bool,
    /// Colour the interface (accent, panels, menus) after the playing song's cover.
    pub theme_from_cover: bool,
    /// The blurred cover and its colours behind the app.
    pub cover_backdrop: bool,
    /// Play the looping videos that some albums have instead of their still cover.
    pub animated_covers: bool,
    /// The theme file in use (its id); empty = the built-in look.
    pub theme: String,
    /// A mirror image below the cover in the full-screen player.
    pub cover_reflection: bool,
    /// A rainbow foil sheen on the cover that follows the mouse.
    pub cover_holo: bool,
    /// Drifting colour fields from the cover instead of the blurred cover as backdrop.
    pub fluid_backdrop: bool,
    /// Shifts the lyrics against the music (milliseconds, + = later), for latency of speakers or Bluetooth.
    pub lyric_offset_ms: i32,
    /// Lines far from the sung one are softly blurred.
    pub lyric_depth: bool,
    /// How large the whole interface is drawn (1.0 = 100 %).
    pub ui_scale: f32,
    /// How far a notch of the mouse wheel scrolls, against egui's own step (1.0).
    pub scroll_speed: f32,
    /// Scrobbling to Last.fm: the account name and its session key (a secret; empty: off).
    pub lastfm_user: String,
    pub lastfm_session: String,
    /// Scrobbling to `ListenBrainz`: the account name and its user token (a secret; empty: off).
    pub listenbrainz_user: String,
    pub listenbrainz_token: String,
    /// The Winamp look.
    pub winamp: WinampSettings,
    /// How the next cover takes over in the full-screen player.
    pub cover_effect: crate::cover3d::CoverEffect,
    /// Serve the now-playing overlay page on localhost, and the port for it.
    pub overlay: bool,
    pub overlay_port: u16,
    /// Listen on 0.0.0.0 so other devices on the network can reach the overlay and API.
    pub overlay_lan: bool,
    /// Web pages from any site may read the overlay API (off: only the overlay page itself and
    /// local files / OBS browser sources).
    pub overlay_any_origin: bool,
    /// Serve the JSON API (`/api/now`, `/api/cover`).
    pub overlay_api: bool,
    /// Look for a new version at startup (and every few hours).
    pub check_updates: bool,
    /// Download and install new versions without asking.
    pub auto_update: bool,
    /// Closing the window keeps oxytide running in the tray.
    pub close_to_tray: bool,
    /// How one track leads into the next.
    pub transition: TransitionMode,
    /// Crossfade length in seconds.
    pub crossfade_secs: f32,
    /// Make songs about equally loud (TIDAL's `ReplayGain` values).
    pub normalize: bool,
    /// … by album instead of by song: an album's quiet and loud songs stay as they are.
    pub normalize_album: bool,
    /// The best quality to stream (less needs less data).
    pub stream_quality: StreamQuality,
    /// The quality downloaded songs are saved in.
    pub download_quality: StreamQuality,
    /// Where downloads go (empty: `<data>/oxytide/downloads`).
    pub download_dir: String,
    /// Space downloads may take at most (GB, 0: no limit).
    pub download_limit_gb: f32,
    /// Space downloads always leave free on the disk (GB).
    pub download_min_free_gb: f32,
    /// Downloads wait until this is switched off again.
    pub downloads_paused: bool,
    /// Told once that there is no tray icon on this desktop.
    pub no_tray_noted: bool,
    /// The last year whose Rewind was opened (the settings button points to it until then).
    pub rewind_seen: i32,

    pub eq: EqSettings,
    pub recent_searches: Vec<String>,
    /// Library sidebar shows names (true) or only covers (false).
    pub sidebar_expanded: bool,
    /// The track that was playing when the app was last used.
    pub last_track: Option<Track>,
    /// Where in that track playback was when the app was closed (seconds).
    pub last_position: f64,
    /// Playlist/album/mix the last track was played from (`None` for single songs).
    pub last_source: Option<String>,
    /// Which search hint the last start showed (the next start shows another one).
    pub last_search_hint: usize,
    /// Jams: the server (`host:port`; empty: the built-in one, read through `jam_server()`), the name the others see (empty: the
    /// account's), and how much earlier this app's sound starts, for headphones that lag (ms,
    /// read through `jam_offset_ms()`).
    pub jam_server: String,
    pub jam_name: String,
    pub jam_offset_ms: i32,
    /// Jams: the start dialog's switches as last set (preferences, not jam data): friends connect
    /// straight to this app, and join from Discord.
    pub jam_direct: bool,
    pub jam_discord: bool,
}

/// The Winamp look: whether it is on and how it is set up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WinampSettings {
    pub enabled: bool,
    /// The skin's file name in the skins folder; empty: Oxytide's own.
    pub skin: String,
    pub double: bool,
    pub equalizer: bool,
    pub playlist: bool,
    /// The main window rolled up to its title bar.
    pub shade: bool,
    /// The clock counts down.
    pub remaining: bool,
    /// Above other windows (Winamp's A); not every desktop allows it.
    pub on_top: bool,
    pub vis: VisMode,
    /// Left/right balance, -1 … 1 (only while the Winamp look is on).
    pub balance: f32,
}

impl Default for WinampSettings {
    fn default() -> Self {
        Self { enabled: false, skin: String::new(), double: false, equalizer: true, playlist: true, shade: false, remaining: false, on_top: false, vis: VisMode::Spectrum, balance: 0.0 }
    }
}

/// What the little display of the Winamp look shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VisMode {
    #[default]
    Spectrum,
    Oscilloscope,
    Off,
}

/// The best stream quality to ask TIDAL for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StreamQuality {
    /// The best there is (in practice lossless FLAC, about 1 GB per 10 hours more than High).
    #[default]
    Lossless,
    /// AAC, 320 kbit/s.
    High,
    /// AAC, 96 kbit/s (for slow or metered connections).
    Low,
}

impl StreamQuality {
    /// TIDAL's name of the best quality to try.
    pub fn api(self) -> &'static str {
        match self {
            StreamQuality::Lossless => "HI_RES_LOSSLESS",
            StreamQuality::High => "HIGH",
            StreamQuality::Low => "LOW",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            access_token: String::new(),
            refresh_token: String::new(),
            user_id: None,
            user_name: String::new(),
            user_picture: String::new(),
            country_code: "US".to_string(),
            volume: 0.8,
            output_device: String::new(),
            shuffle: false,
            repeat: RepeatMode::Off,
            autoplay_radio: true,
            discord: true,
            discord_when_paused: false,
            discord_format: crate::presence::DiscordFormat::default(),
            media_keys: true,
            tray: false,
            link_handler: true,
            theme_from_cover: true,
            cover_backdrop: true,
            animated_covers: true,
            theme: String::new(),
            cover_reflection: true,
            cover_holo: true,
            fluid_backdrop: false,
            lyric_offset_ms: 0,
            lyric_depth: true,
            ui_scale: 1.0,
            scroll_speed: 2.0,
            lastfm_user: String::new(),
            lastfm_session: String::new(),
            listenbrainz_user: String::new(),
            listenbrainz_token: String::new(),
            winamp: WinampSettings::default(),
            cover_effect: crate::cover3d::CoverEffect::default(),
            overlay: false,
            overlay_port: 7788,
            overlay_lan: false,
            overlay_any_origin: false,
            overlay_api: false,
            check_updates: true,
            auto_update: false,
            close_to_tray: false,
            transition: TransitionMode::Off,
            crossfade_secs: 6.0,
            normalize: true,
            normalize_album: false,
            stream_quality: StreamQuality::Lossless,
            jam_server: String::new(),
            jam_name: String::new(),
            jam_offset_ms: 0,
            jam_direct: false,
            jam_discord: false,
            download_quality: StreamQuality::Lossless,
            download_dir: String::new(),
            download_limit_gb: 0.0,
            download_min_free_gb: 2.0,
            downloads_paused: false,
            no_tray_noted: false,
            rewind_seen: 0,
            eq: EqSettings::default(),
            recent_searches: Vec::new(),
            sidebar_expanded: false,
            last_track: None,
            last_position: 0.0,
            last_source: None,
            last_search_hint: usize::MAX,
        }
    }
}

impl Settings {
    pub fn transition(&self) -> Transition {
        Transition { mode: self.transition, seconds: self.crossfade_secs }
    }

    pub fn normalize(&self) -> crate::audio::Normalize {
        match (self.normalize, self.normalize_album) {
            (false, _) => crate::audio::Normalize::Off,
            (true, false) => crate::audio::Normalize::Track,
            (true, true) => crate::audio::Normalize::Album,
        }
    }

    /// The scrobbling accounts that are connected.
    pub fn scrobble_accounts(&self) -> crate::scrobble::Accounts {
        crate::scrobble::Accounts { lastfm_session: self.lastfm_session.clone(), listenbrainz_token: self.listenbrainz_token.clone() }
    }

    pub fn is_logged_in(&self) -> bool {
        !self.refresh_token.is_empty()
    }

    fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("oxytide")
            .join("settings.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    /// The jam server to start and join with: the one set, or else the built-in one.
    pub fn jam_server(&self) -> &str {
        match self.jam_server.trim() {
            "" => DEFAULT_JAM_SERVER,
            set => set,
        }
    }

    /// The jam offset within its range (±500 ms), whatever the file says.
    pub fn jam_offset_ms(&self) -> i32 {
        self.jam_offset_ms.clamp(-JAM_OFFSET_MAX_MS, JAM_OFFSET_MAX_MS)
    }

    fn load_from(path: &std::path::Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else { return Settings::default() };
        #[cfg(unix)]
        {
            // older versions wrote the file (it holds the sign-in) readable for everyone
            use std::os::unix::fs::PermissionsExt;
            if std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o077 != 0) {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
        }
        serde_json::from_str(&text).unwrap_or_else(|e| {
            // keep the damaged file: the next save would otherwise throw away the sign-in and every setting
            let backup = path.with_extension("json.broken");
            let kept = crate::fsx::write_private(&backup, text.as_bytes()).is_ok();
            log::warn!("settings parse error ({e}), using defaults{}", if kept { format!("; the old file is kept as {}", backup.display()) } else { String::new() });
            Settings::default()
        })
    }

    pub fn save(&self) {
        // demo runs (screenshots) work on made-up settings: they must never replace the real ones
        #[cfg(debug_assertions)]
        if crate::demo::enabled() {
            return;
        }
        self.save_to(&Self::path());
    }

    fn save_to(&self, path: &std::path::Path) {
        match serde_json::to_string_pretty(self) {
            // private (it holds the sign-in) and atomic (a crash while saving cannot leave half a file)
            Ok(text) => {
                if let Err(e) = crate::fsx::write_private(path, text.as_bytes()) {
                    log::warn!("failed to save settings: {e}");
                }
            }
            Err(e) => log::warn!("failed to serialize settings: {e}"),
        }
    }
}

/// The interface size that is used for `wanted`: between 50 and 200 %, 100 % for nonsense.
pub fn ui_scale(wanted: f32) -> f32 {
    if wanted.is_finite() { wanted.clamp(0.5, 2.0) } else { 1.0 }
}

/// egui's own step for a notch of the mouse wheel, in points.
pub const WHEEL_STEP: f32 = 40.0;

pub const JAM_OFFSET_MAX_MS: i32 = 500;
/// The jam server used while none is set (replaceable in Settings, Jam).
pub const DEFAULT_JAM_SERVER: &str = "jam.nein.live:25660";

/// How far a notch of the mouse wheel scrolls (in points) at the speed `wanted`.
pub fn wheel_step(wanted: f32) -> f32 {
    WHEEL_STEP * if wanted.is_finite() { wanted.clamp(0.5, 5.0) } else { 2.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interface_size_stays_usable() {
        assert!((ui_scale(1.25) - 1.25).abs() < f32::EPSILON);
        assert!((ui_scale(0.2) - 0.5).abs() < f32::EPSILON);
        assert!((ui_scale(5.0) - 2.0).abs() < f32::EPSILON);
        assert!((ui_scale(f32::NAN) - 1.0).abs() < f32::EPSILON);
        // files written before the option existed open at 100 %
        let s: Settings = serde_json::from_str(r#"{"volume": 0.5}"#).unwrap();
        assert!((s.ui_scale - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn the_wheel_scrolls_further_than_eguis_own_step_and_stays_sane() {
        // files written before the option existed scroll at the new speed
        let s: Settings = serde_json::from_str(r#"{"volume": 0.5}"#).unwrap();
        assert!((wheel_step(s.scroll_speed) - 80.0).abs() < f32::EPSILON);
        assert!((wheel_step(1.0) - WHEEL_STEP).abs() < f32::EPSILON);
        assert!((wheel_step(0.0) - 20.0).abs() < f32::EPSILON);
        assert!((wheel_step(99.0) - 200.0).abs() < f32::EPSILON);
        assert!((wheel_step(f32::NAN) - 80.0).abs() < f32::EPSILON);
    }

    #[test]
    fn old_settings_without_jam_fields_still_load() {
        let s: Settings = serde_json::from_str(r#"{"refresh_token": "r", "volume": 0.5}"#).unwrap();
        assert_eq!(s.refresh_token, "r");
        assert_eq!((s.jam_server.as_str(), s.jam_name.as_str(), s.jam_offset_ms()), ("", "", 0));
        let s: Settings = serde_json::from_str(r#"{"jam_offset_ms": 9000}"#).unwrap();
        assert_eq!(s.jam_offset_ms(), 500);
        let s: Settings = serde_json::from_str(r#"{"jam_offset_ms": -9000}"#).unwrap();
        assert_eq!(s.jam_offset_ms(), -500);
    }

    #[test]
    fn an_empty_jam_server_means_the_built_in_one() {
        assert_eq!(Settings::default().jam_server(), "jam.nein.live:25660");
        let s: Settings = serde_json::from_str(r#"{"jam_server": "  "}"#).unwrap();
        assert_eq!(s.jam_server(), DEFAULT_JAM_SERVER);
        let s: Settings = serde_json::from_str(r#"{"jam_server": " jam.example.org:9000 "}"#).unwrap();
        assert_eq!(s.jam_server(), "jam.example.org:9000");
    }

    #[test]
    fn old_settings_have_the_beta_switches_off() {
        let s: Settings = serde_json::from_str(r#"{"refresh_token": "r", "jam_server": "jam.example.org"}"#).unwrap();
        assert!(!s.jam_direct && !s.jam_discord);
        assert!(!Settings::default().jam_direct && !Settings::default().jam_discord);
    }

    #[test]
    fn a_damaged_file_is_kept_aside_and_saving_is_private() {
        let dir = std::env::temp_dir().join(format!("oxytide-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "{\"refresh_token\": \"abc\", oops").unwrap();
        let s = Settings::load_from(&path);
        assert_eq!(s.refresh_token, "");
        assert!(std::fs::read_to_string(dir.join("settings.json.broken")).unwrap().contains("abc"));

        let s = Settings { refresh_token: "xyz".into(), ..Settings::default() };
        s.save_to(&path);
        assert_eq!(Settings::load_from(&path).refresh_token, "xyz");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_of_0_8_4_load_with_the_removed_options_ignored() {
        // the options that are gone (song cache, plugins, visualizer, glow, recorder) must not
        // cost the sign-in or any other setting
        let old = r#"{
            "access_token": "a", "refresh_token": "r", "user_id": 7, "user_name": "N",
            "volume": 0.5, "tray": true, "close_to_tray": true, "stream_quality": "High",
            "noctalia_visualizer": true, "plugins_enabled": true, "plugin_dev_mode": false,
            "plugin_cfg": {"x": {"y": 1}}, "lyric_glow": true, "overlay_recording": true,
            "cache_audio": true, "cache_limit_gb": 4.0, "overlay_port": 7790
        }"#;
        let dir = std::env::temp_dir().join(format!("oxytide-config-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, old).unwrap();
        let s = Settings::load_from(&path);
        assert_eq!((s.access_token.as_str(), s.refresh_token.as_str(), s.user_id), ("a", "r", Some(7)));
        assert!(s.tray && s.close_to_tray);
        assert_eq!(s.stream_quality, StreamQuality::High);
        assert_eq!(s.overlay_port, 7790);
        assert!((s.volume - 0.5).abs() < f32::EPSILON);
        assert!(!dir.join("settings.json.broken").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
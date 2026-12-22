//! The egui application: login, library, search, player, equaliser and settings.

mod eq_view;
mod jam;
mod jam_view;
mod settings_kit;
mod settings_view;
mod themes_ui;
mod winamp_view;

use std::collections::HashSet;

use crate::lru::Lru;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Color32, RichText, TextureHandle};

use crate::audio::{Audio, AudioCmd, AudioEv, OutputDevice};
use crate::config::{RepeatMode, Settings};
use crate::system::{NowPlaying, SysEvent, System};
use crate::update::{self, Release, UpdateEv, Updater};
use crate::transition::TransitionMode;
use crate::discord::{Discord, DiscordCmd};
use crate::scrobble::{ScrobbleCmd, ScrobbleEv, Service};
use crate::eq::EqShared;
use crate::link;
use crate::nav::shuffle_with;
use crate::model::{format_duration, Album, Artist, ArtistPage, CreditGroup, ImportTrack, Lyrics, Playlist, SearchResults, Track};
use crate::net::{Cmd, Ev, Net, Opened};
use crate::ui::{
    self, action_button, icon_button, icons, pill, play_button, pointer_on_hover,
    thin_slider, Icon, accent, BG, CARD, CARD_HOVER, LINE, TEXT_DIM,
};

const COVER_ROW: u32 = 160;
const COVER_NOW: u32 = 320;

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Search,
    Playlists,
    Artist,
    Import,
    Rewind,
}

/// One track of a Spotify playlist being imported, and its TIDAL match.
struct ImportItem {
    src: ImportTrack,
    found: Option<Track>,
    /// The match agrees on title, artist and length.
    sure: bool,
    selected: bool,
    /// Matching for this track has finished.
    checked: bool,
}

struct ImportState {
    job: u64,
    cover: Option<String>,
    items: Vec<ImportItem>,
    /// The playlist itself has been read (matching may still be running).
    loaded: bool,
    /// Name of the TIDAL playlist to create.
    title: String,
}

/// A place the user can navigate back or forward to.
#[derive(Clone)]
enum Loc {
    Home,
    Search,
    Playlist(OpenPlaylist),
    Artist(u64),
    Import(u64),
    Rewind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchTab {
    All,
    Tracks,
    Albums,
    Artists,
    Playlists,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NowTab {
    Lyrics,
    Credits,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum SettingsTab {
    Playback,
    Equalizer,
    Downloads,
    Appearance,
    Discord,
    Jam,
    Scrobbling,
    Overlay,
    System,
    Shortcuts,
    Account,
}

const LIKED_UUID: &str = "liked";

/// A song in a jam that does not play here.
const JAM_UNAVAILABLE: &str = "This song isn't available for you, the others keep listening";

/// A track as the overlay API describes it.
fn overlay_brief(t: &Track) -> crate::overlay::Brief {
    crate::overlay::Brief {
        id: t.id,
        title: t.title.clone(),
        artist: t.artist_name(),
        artists: t.artist_list().iter().map(|a| a.name.clone()).collect(),
        album: t.album_title(),
        cover: t.cover_url(COVER_NOW).unwrap_or_default(),
        duration: f64::from(t.duration),
        url: t.url.clone().unwrap_or_else(|| format!("https://tidal.com/browse/track/{}", t.id)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlAction {
    Open,
    Play,
    Share(ShareTarget),
    /// Title, description and cover.
    Edit,
    Delete,
}

/// Which service's link "Share" copies.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ShareTarget {
    Tidal,
    Spotify,
    Youtube,
    /// linkhop page listing every service.
    All,
}

/// What a card or library row needs to know to draw its indicators and menu.
struct CardState {
    playing_here: bool,
    playing: bool,
    own: bool,
    /// Albums and artists can be shared as a linkhop link.
    shareable: bool,
    bars: [f32; VIZ_BARS],
}

enum Dialog {
    Edit {
        uuid: String,
        title: String,
        description: String,
        /// Image chosen for the new cover.
        cover: Option<std::path::PathBuf>,
        /// The playlist's current cover, to show.
        current: Option<String>,
        /// Go back to the generated cover.
        remove: bool,
    },
    Delete { uuid: String, title: String },
    Create { text: String },
    /// Join a jam: the code as typed, the server (empty: the local network), why it failed last.
    JamJoin { code: String, server: String, error: Option<String> },
    /// Start a jam: the name (asked only while there is none), the server (empty: the local
    /// network), and whether friends connect directly.
    JamStart { name: String, server: String, direct: bool },
    /// A name to go by in jams, asked before the first one; then what was asked for.
    JamName { name: String, then: jam::JamIntent },
    /// The creator removes someone (asked first).
    JamKick { sender: crate::jam::seal::SenderId, name: String },
}

/// What the update check and installation are doing.
#[derive(Default)]
struct UpdateState {
    /// A newer release, if one was found.
    available: Option<Release>,
    status: UpdateStatus,
    /// Seconds since start of the last check (None = never).
    last_check: Option<Instant>,
    started: Option<Instant>,
}

#[derive(Default, Clone, PartialEq)]
enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Downloading(f32),
    /// Installed; takes effect after a restart.
    Installed,
    Failed(String),
}

struct User {
    name: String,
    country: String,
}

struct DeviceCode {
    user_code: String,
    uri: String,
    uri_complete: Option<String>,
}

#[derive(Clone)]
struct OpenPlaylist {
    uuid: String,
    title: String,
    creator: String,
    description: String,
    cover: Option<String>,
    tracks: Vec<Track>,
    loading: bool,
}

/// The song that plays as it comes in, and how it goes out to the sound server.
#[derive(Clone, Debug)]
struct Signal {
    codec: Option<String>,
    rate: u32,
    channels: u16,
    bits: Option<u32>,
    loudness: Option<crate::audio::Loudness>,
    out_rate: u32,
    out_format: String,
}

pub struct App {
    cfg: Settings,
    net: Net,
    audio: Audio,
    discord: Discord,
    /// Release types of albums found out so far (`None`: the lookup failed).
    album_meta: Lru<u64, Option<crate::presence::AlbumMeta>>,
    /// The audio quality of the song, for the status's {quality}.
    discord_quality: String,
    /// Which text field of the Discord settings was used last (a clicked variable goes there).
    discord_focus: usize,
    scrobbler: crate::scrobble::Scrobbler,
    /// The playing stream's sample rate and channels.
    now_format: (u32, u16),
    /// What the current song is and how it goes out (Settings › Playback › Signal path).
    now_signal: Option<Signal>,
    /// The Winamp look, while it is shown.
    winamp: Option<Box<winamp_view::WinampView>>,
    /// A skin file picked in the file dialog.
    winamp_pick: Option<std::sync::mpsc::Receiver<std::path::PathBuf>>,
    /// Leaving the Winamp look: the window size to go back to, while it is asked for.
    winamp_unsize: Option<(egui::Vec2, Option<winamp_view::SizeAsked>)>,
    /// How long the current song has really played (for scrobbling).
    listen: crate::scrobble::Listen,
    /// Linking Last.fm: the page where the listener allows it, while Oxytide waits.
    lastfm_page: Option<String>,
    /// The `ListenBrainz` token being typed, and whether it is being checked.
    listenbrainz_input: String,
    listenbrainz_checking: bool,
    /// Why linking a scrobbling service failed last.
    scrobble_note: Option<(crate::scrobble::Service, String)>,
    album_asked: HashSet<u64>,
    /// Pictures of artists whose songs did not bring one along (`None`: asked, nothing there yet).
    artist_pics: Lru<u64, Option<String>>,
    /// A song whose Discord line waits for its album's type: (track id, since when).
    discord_wait: Option<(u64, Instant)>,

    user: Option<User>,
    device_code: Option<DeviceCode>,
    login_busy: bool,

    view: View,
    playlists: Vec<Playlist>,
    playlists_loading: bool,
    open_playlist: Option<OpenPlaylist>,
    search_query: String,
    results: Option<SearchResults>,
    search_loading: bool,
    search_pending: Option<Instant>,
    search_tab: SearchTab,
    history: Vec<Loc>,
    forward_history: Vec<Loc>,
    current_artist: Option<u64>,
    artist_pages: Lru<u64, ArtistPage>,
    artist_all_tracks: bool,
    link_rx: std::sync::mpsc::Receiver<String>,
    home: Vec<(String, Vec<Playlist>)>,
    radio_for: Option<u64>,
    /// The open list shows only the songs with these words, in this order.
    list_filter: String,
    list_sort: ListSort,
    liked_ids: HashSet<u64>,
    playing_from: Option<String>,
    pending_play: Option<String>,
    /// Saved songs, for playing without a connection.
    downloads: crate::download::Downloads,
    /// Requests fail for lack of a connection: only saved songs play.
    offline: bool,
    /// When to try the connection again while offline.
    offline_probe: Instant,
    /// The library shows only what is downloaded.
    library_downloads: bool,
    /// "Delete all downloads" was clicked once: the next click deletes them.
    confirm_clear_downloads: bool,
    /// The listening year on show, whether it is loading, the month picked in it, and since when
    /// it is shown (its parts appear one after the other).
    rewind: Option<crate::model::Rewind>,
    rewind_loading: bool,
    rewind_month: Option<u32>,
    rewind_since: Instant,
    /// The open window's Wayland surface, and a token to bring it to the front with.
    #[cfg(target_os = "linux")]
    surface: Option<crate::activation::Surface>,
    /// The surface of the window just closed to the tray, until it is off the screen.
    #[cfg(target_os = "linux")]
    closed_surface: Option<crate::activation::Surface>,
    /// When the window was opened (the settings button calls for the Rewind after that).
    window_opened: Instant,
    #[cfg(target_os = "linux")]
    activation_token: Option<String>,
    /// The desktop has no tray for the icon.
    no_tray: bool,
    /// The song row under the pointer, and since when.
    hover: Option<(u64, Instant)>,
    /// Songs made ready to play lately (see `prepare_hovered`).
    prepared: std::collections::VecDeque<(u64, Instant)>,
    /// The folder dialog for downloads, while it is open.
    download_pick: Option<std::sync::mpsc::Receiver<std::path::PathBuf>>,
    dialog: Option<Dialog>,
    /// The open window's context; `None` while there is no window.
    egui_ctx: Option<egui::Context>,
    /// Something asked for the window while there was none.
    window_wanted: bool,
    /// The window is closing because it goes to the tray, not because the app quits.
    closing_to_tray: bool,
    /// The GPU side of the window that closed, to give back once it is gone.
    #[cfg(target_os = "linux")]
    pub egl: crate::egl::Closing,
    sync_budget: u32,
    last_query: String,

    queue: Vec<Track>,
    queue_index: usize,
    shuffle_order: Vec<usize>,
    shuffle_pos: usize,
    current: Option<Track>,
    playing: bool,
    finished: bool,
    position: f64,
    /// When `position` was last set: the engine reports every 200 ms, the lyrics want smooth time.
    position_at: Instant,
    duration: f64,
    now_quality: String,
    /// Track whose stream is being resolved and loaded (rapid skips drop older ones).
    loading: Option<u64>,
    /// Tracks in a row that could not be played.
    stream_failures: u32,
    /// The song of the last session and where it stopped: play continues from there.
    resume: Option<(u64, f64)>,
    /// Seek to this as soon as the song has loaded.
    start_seek: Option<f64>,
    /// When the playing position was last written to the settings.
    position_saved: Instant,
    /// What the song cache takes on disk, and when that was measured.
    /// All caches together, for the System page.
    cache_total: Measured,
    /// Start the song that is being loaded as soon as it is ready (a pause meanwhile clears this).
    autoplay: bool,
    scrub: f64,
    scrubbing: bool,

    devices: Vec<OutputDevice>,
    settings_open: bool,
    import: Option<ImportState>,
    import_job: u64,
    queue_open: bool,
    /// Sidebar animation: 0 = covers only, 1 = with names.
    sidebar_t: f32,
    /// Recent-searches dropdown under the search field.
    search_popup: bool,
    search_popup_rect: egui::Rect,
    /// Volume to return to when unmuting.
    unmuted_volume: f32,
    /// The upcoming track handed to the audio engine: (queue index, shuffle position, track id).
    preload: Option<(usize, Option<usize>, u64)>,
    /// A jam being opened or joined (and whether this app opens it), and the jam once it is on.
    jam_pending: Option<jam::Pending>,
    jam: Option<Box<jam::JamState>>,
    /// The jam (code, people) the Discord status was last told of.
    discord_party: Option<(crate::jam::code::Code, usize)>,
    /// The queue panel shows the jam instead of the queue.
    jam_tab: bool,
    /// How long the output takes to play what it is given (ms), as the engine last said.
    out_latency_ms: u32,
    /// Preloading failed: not again before this moment.
    preload_retry: Option<Instant>,
    updater: Updater,
    update: UpdateState,
    overlay: crate::overlay::Overlay,
    /// The cover of the full-screen player and how long the next flood of it should take.
    cover3d: crate::cover3d::Cover3d,
    /// Animated covers (the looping videos some albums have).
    animated: crate::animcover::Covers,
    cover_flood_secs: f32,
    /// The line shown in the empty search field (index into `SEARCH_HINTS`), chosen once per start.
    search_hint: usize,
    /// When the song last changed (the cover transition runs from then on).
    track_changed: Instant,
    /// Cover image picked in the edit dialog: file dialog result and preview.
    cover_pick: Option<std::sync::mpsc::Receiver<std::path::PathBuf>>,
    cover_preview: Option<TextureHandle>,
    /// Last click on a playlist in the collapsed sidebar.
    lib_click: Option<(String, Instant)>,
    /// Media keys / tray integration.
    system: System,
    /// The window is hidden (in the tray).
    window_hidden: bool,
    /// When the last frame began.
    frame_at: Instant,
    /// When the window was hidden last.
    hidden_at: Instant,
    /// Quit for real, even with "close to tray".
    quitting: bool,
    /// What the desktop's media controls were last told: (track id, playing).
    sys_sent: Option<(Option<u64>, bool)>,
    /// The playback position jumped; tell the desktop again.
    sys_dirty: bool,
    now_open: bool,
    now_tab: NowTab,
    info_for: Option<u64>,
    lyrics: Option<Lyrics>,
    credits: Option<Vec<CreditGroup>>,
    lyrics_view: crate::lyrics::View,
    viz: [f32; VIZ_BARS],
    viz_ref: f32,
    avatar_rect: egui::Rect,
    settings_tab: SettingsTab,
    /// The theme files.
    themes: themes_ui::Themes,
    profile_menu_open: bool,
    liked_count: Option<usize>,

    eq_shared: Arc<EqShared>,
    eq_selected: usize,
    eq_new_name: String,

    textures: Textures,
    requested: HashSet<String>,
    /// Colours sampled from each loaded cover, used for the wallpaper.
    palettes: Lru<String, [Color32; 3]>,
    /// Tiny blurred copies of covers, stretched behind the UI.
    blur_tex: Lru<String, TextureHandle>,
    /// The wallpaper colours currently shown (eased towards the song's).
    bg_colors: [Color32; 3],
    /// The interface colours currently shown (eased the same way).
    theme: ui::Theme,
    theme_glide: ui::Glide<ui::Theme>,
    bg_glide: ui::Glide<[Color32; 3]>,
    /// The last song colours found; kept while the next cover is still loading, so the colours
    /// do not flash to the defaults and back at every song change.
    last_palette: Option<[Color32; 3]>,
    /// The cover shown in the player bar: stays until the new one is loaded.
    bar_cover: Option<String>,
    /// Backdrop currently shown, the one fading out, and the fade progress.
    wall_url: Option<String>,
    wall_prev: Option<String>,
    wall_t: f32,
    wall_tried: HashSet<String>,

    toast: Option<(String, Instant)>,
    #[cfg(debug_assertions)]
    shot: debug_shot::Shot,
    dirty: bool,
    last_save: Instant,
}

impl App {
    pub fn new(start_link: Option<String>) -> anyhow::Result<Self> {

        let cfg = Settings::load();
        #[cfg(debug_assertions)]
        let cfg = if crate::demo::enabled() { crate::demo::settings(cfg) } else { cfg };
        let tokens = crate::tidal::Tokens {
            access_token: cfg.access_token.clone(),
            refresh_token: cfg.refresh_token.clone(),
            expires_in: 0,
            token_type: "Bearer".to_string(),
            user_id: cfg.user_id,
        };
        let net = Net::spawn(cfg.country_code.clone(), tokens)?;
        net.send(Cmd::SetQuality(cfg.stream_quality.api().to_string()));
        let eq_shared = EqShared::new(cfg.eq.clone());
        let audio = Audio::spawn(cfg.volume, cfg.output_device.clone(), eq_shared.clone(), cfg.transition(), cfg.normalize());
        let discord = Discord::spawn(cfg.discord);
        discord.send(DiscordCmd::KeepWhenPaused(cfg.discord_when_paused));
        discord.send(DiscordCmd::SetFormat(cfg.discord_format.clone()));
        let scrobbler = crate::scrobble::Scrobbler::spawn(cfg.scrobble_accounts());

        let logged_in = cfg.is_logged_in();
        let mut downloads = crate::download::Downloads::new((!cfg.download_dir.is_empty()).then(|| std::path::PathBuf::from(&cfg.download_dir)));
        downloads.set_limits(cfg.download_limit_gb, cfg.download_min_free_gb);
        downloads.paused = cfg.downloads_paused;
        downloads.quality = cfg.download_quality.api().to_string();
        if let Some(id) = cfg.user_id.filter(|_| logged_in) {
            // saved songs play before (or without) the network answering
            downloads.sign_in(id);
        }
        let user = logged_in.then(|| User {
            name: cfg.user_name.clone(),
            country: cfg.country_code.clone(),
        });

        let mut app = Self {
            playlists_loading: logged_in,
            cfg,
            net,
            audio,
            discord,
            album_meta: Lru::new(METADATA_ENTRIES),
            discord_quality: String::new(),
            discord_focus: 1,
            scrobbler,
            now_format: (0, 2),
            now_signal: None,
            winamp: None,
            winamp_pick: None,
            winamp_unsize: None,
            listen: crate::scrobble::Listen::default(),
            lastfm_page: None,
            listenbrainz_input: String::new(),
            listenbrainz_checking: false,
            scrobble_note: None,
            album_asked: HashSet::new(),
            artist_pics: Lru::new(METADATA_ENTRIES),
            discord_wait: None,
            user,
            device_code: None,
            login_busy: false,
            view: View::Playlists,
            playlists: Vec::new(),
            open_playlist: None,
            search_query: String::new(),
            results: None,
            search_loading: false,
            search_pending: None,
            search_tab: SearchTab::All,
            history: Vec::new(),
            forward_history: Vec::new(),
            current_artist: None,
            artist_pages: Lru::new(ARTIST_PAGES),
            artist_all_tracks: false,
            link_rx: if cfg!(debug_assertions) && std::env::var_os("OXYTIDE_SHOT").is_some() {
                std::sync::mpsc::channel().1
            } else {
                crate::ipc::listen()
            },
            home: Vec::new(),
            radio_for: None,
            list_filter: String::new(),
            list_sort: ListSort::Original,
            liked_ids: HashSet::new(),
            playing_from: None,
            pending_play: None,
            downloads,
            offline: false,
            offline_probe: Instant::now(),
            library_downloads: false,
            confirm_clear_downloads: false,
            download_pick: None,
            no_tray: false,
            hover: None,
            prepared: std::collections::VecDeque::new(),
            #[cfg(target_os = "linux")]
            surface: None,
            #[cfg(target_os = "linux")]
            closed_surface: None,
            window_opened: Instant::now(),
            #[cfg(target_os = "linux")]
            activation_token: None,
            rewind: None,
            rewind_loading: false,
            rewind_month: None,
            rewind_since: Instant::now(),
            dialog: None,
            egui_ctx: None,
            window_wanted: true,
            closing_to_tray: false,
            #[cfg(target_os = "linux")]
            egl: crate::egl::Closing::default(),
            sync_budget: 0,
            last_query: String::new(),
            queue: Vec::new(),
            queue_index: 0,
            shuffle_order: Vec::new(),
            shuffle_pos: 0,
            current: None,
            playing: false,
            finished: false,
            position: 0.0,
            position_at: Instant::now(),
            duration: 0.0,
            now_quality: String::new(),
            loading: None,
            stream_failures: 0,
            resume: None,
            start_seek: None,
            position_saved: Instant::now(),
            cache_total: Measured::default(),
            autoplay: true,
            scrub: 0.0,
            scrubbing: false,
            devices: Vec::new(),
            settings_open: false,
            import: None,
            import_job: 0,
            queue_open: false,
            sidebar_t: 0.0,
            search_popup: false,
            search_popup_rect: egui::Rect::NOTHING,
            unmuted_volume: 0.8,
            preload: None,
            preload_retry: None,
            jam_pending: None,
            discord_party: None,
            jam_tab: false,
            jam: None,
            out_latency_ms: 0,
            now_open: false,
            now_tab: NowTab::Lyrics,
            info_for: None,
            lyrics: None,
            credits: None,
            lyrics_view: crate::lyrics::View::default(),
            viz: [0.0; VIZ_BARS],
            viz_ref: -40.0,
            avatar_rect: egui::Rect::NOTHING,
            settings_tab: SettingsTab::Playback,
            themes: themes_ui::Themes::load(),
            lib_click: None,
            overlay: crate::overlay::Overlay::new(),
            cover3d: crate::cover3d::Cover3d::default(),
            animated: crate::animcover::Covers::default(),
            cover_flood_secs: 1.4,
            search_hint: 0,
            track_changed: Instant::now(),
            updater: Updater::new(),
            update: UpdateState::default(),
            cover_pick: None,
            cover_preview: None,
            system: System::new(),
            window_hidden: false,
            frame_at: Instant::now(),
            hidden_at: Instant::now(),
            quitting: false,
            sys_sent: None,
            sys_dirty: false,
            profile_menu_open: false,
            liked_count: None,
            eq_shared,
            eq_selected: 0,
            eq_new_name: String::new(),
            textures: Textures::new(TEXTURE_BYTES),
            requested: HashSet::new(),
            palettes: Lru::new(METADATA_ENTRIES),
            blur_tex: Lru::new(BACKDROPS),
            bg_colors: ui::DEFAULT_PALETTE,
            theme: ui::Theme::default(),
            theme_glide: ui::Glide::new(ui::Theme::default()),
            bg_glide: ui::Glide::new(ui::DEFAULT_PALETTE),
            last_palette: None,
            bar_cover: None,
            wall_url: None,
            wall_prev: None,
            wall_t: 1.0,
            wall_tried: HashSet::new(),
            toast: None,
            #[cfg(debug_assertions)]
            shot: debug_shot::Shot::from_env(),
            dirty: false,
            last_save: Instant::now(),
        };

        // a different hint in the search field at every start
        app.search_hint = next_search_hint(app.cfg.last_search_hint);
        app.cfg.last_search_hint = app.search_hint;
        app.dirty = true;
        if app.cfg.volume > 0.0 {
            app.unmuted_volume = app.cfg.volume;
        }
        app.system.set_media(app.cfg.media_keys);
        app.system.set_tray(app.cfg.tray);
        if logged_in {
            // Show the last known account data immediately; fresh data replaces it.
            if let Some(list) = crate::cache::read::<Vec<Playlist>>("playlists") {
                app.playlists = list;
            }
            if let Some(home) = crate::cache::read::<Vec<(String, Vec<Playlist>)>>("home") {
                app.home = home;
            }
            if let Some(liked) = crate::cache::read::<Vec<Track>>("tracks-liked") {
                app.liked_count = Some(liked.len());
                app.liked_ids = liked.iter().map(|t| t.id).collect();
            }
            app.playlists_loading = app.playlists.is_empty();
        }
        if let Some(track) = app.cfg.last_track.clone() {
            // Show the last played track; pressing play continues where the last session stopped.
            app.duration = f64::from(track.duration);
            if let Some(at) = resume_position(app.cfg.last_position, track.duration) {
                app.position = at;
                app.resume = Some((track.id, at));
            }
            app.queue = vec![track.clone()];
            app.queue_index = 0;
            // Restore the playlist/album the track came from, positioned at that track.
            let restored = app.cfg.last_source.clone().and_then(|src| {
                let tracks = crate::cache::read::<Vec<Track>>(&format!("tracks-{src}"))?;
                let index = tracks.iter().position(|t| t.id == track.id)?;
                Some((src, tracks, index))
            });
            if let Some((src, tracks, index)) = restored {
                app.queue = tracks;
                app.queue_index = index;
                app.playing_from = Some(src);
                if app.cfg.shuffle {
                    app.rebuild_shuffle(index);
                }
            } else {
                app.radio_for = Some(track.id);
                if logged_in {
                    app.net.send(Cmd::Radio { track_id: track.id });
                }
            }
            if logged_in && !app.downloads.is_saved(track.id) {
                // pressing play continues at once
                app.net.send(Cmd::Prepare { track_id: track.id });
            }
            app.current = Some(track);
            app.finished = true;
        }
        if logged_in {
            // (the home page comes with the user)
            app.net.send(Cmd::LoadUser);
            app.net.send(Cmd::LoadFavorites);
        }
        if let Some(text) = start_link {
            app.open_external(&text);
        }
        #[cfg(windows)]
        if let Some(from) = std::env::var_os("OXYTIDE_INSTALLED_FROM") {
            app.toast(format!("Oxytide is installed. You can delete the downloaded file ({}).", std::path::Path::new(&from).display()));
        }
        Ok(app)
    }

    // ---------------------------------------------------------------- events

    fn handle_net_events(&mut self) {
        while let Some(ev) = self.net.try_recv() {
            // an answer with content: the connection is there
            if matches!(ev, Ev::LoggedIn { .. } | Ev::Playlists(_) | Ev::PlaylistTracks { .. } | Ev::Home(_) | Ev::Search { .. } | Ev::Stream { .. } | Ev::Artist(_)) && self.offline {
                self.offline = false;
                self.toast("Back online".into());
            }
            match ev {
                Ev::Offline => {
                    if !self.offline {
                        self.offline = true;
                        self.offline_probe = Instant::now() + Duration::from_secs(20);
                    }
                }
                Ev::DownloadStream { track_id, info } => self.downloads.resolved(track_id, info),
                Ev::Rewind(rewind) => {
                    if self.rewind.as_ref().is_none_or(|r| r.year != rewind.year) {
                        self.rewind_since = Instant::now();
                        self.rewind_month = None;
                    }
                    self.rewind = Some(*rewind);
                    self.rewind_loading = false;
                }
                Ev::RewindFailed(message) => {
                    self.rewind_loading = false;
                    if self.view == View::Rewind && self.rewind.is_none() {
                        self.toast(format!("Could not load your listening activity: {message}"));
                    }
                }
                Ev::DeviceCode {
                    user_code,
                    uri,
                    uri_complete,
                    ..
                } => {
                    self.device_code = Some(DeviceCode {
                        user_code,
                        uri,
                        uri_complete,
                    });
                }
                // after a sign-out, a request that was still under way must not sign the user in again
                Ev::Tokens(_) | Ev::LoggedIn { .. } if self.user.is_none() && !self.login_busy && self.device_code.is_none() => {}
                Ev::Tokens(tokens) => {
                    self.cfg.access_token = tokens.access_token;
                    self.cfg.refresh_token = tokens.refresh_token;
                    self.cfg.user_id = tokens.user_id;
                    self.dirty = true;
                }
                Ev::LoggedIn {
                    user_id,
                    user_name,
                    picture,
                    country_code,
                } => {
                    self.cfg.user_picture = picture.clone().unwrap_or_default();
                    self.cfg.user_id = Some(user_id);
                    self.cfg.user_name.clone_from(&user_name);
                    self.cfg.country_code.clone_from(&country_code);
                    self.user = Some(User {
                        name: user_name,
                        country: country_code,
                    });
                    self.device_code = None;
                    self.login_busy = false;
                    self.downloads.sign_in(user_id);
                    self.downloads.verified();
                    self.playlists_loading = true;
                    self.view = View::Playlists;
                    self.dirty = true;
                    self.net.send(Cmd::LoadFavorites);
                }
                Ev::Playlists(playlists) => {
                    // an edit changes what the open playlist shows
                    if let Some(open) = &mut self.open_playlist {
                        if let Some(pl) = playlists.iter().find(|p| p.uuid == open.uuid) {
                            open.title = pl.title.clone();
                            open.description = pl.description.clone().unwrap_or_default();
                            open.cover = pl.cover_url();
                        }
                    }
                    self.playlists = playlists;
                    self.playlists_loading = false;
                }
                Ev::PlaylistTracks { uuid, tracks } => {
                    self.downloads.sync(collection_kind(&uuid), &uuid, &tracks);
                    if uuid == LIKED_UUID {
                        self.liked_count = Some(tracks.len());
                        self.liked_ids = tracks.iter().map(|t| t.id).collect();
                    }
                    if self.pending_play.as_deref() == Some(uuid.as_str()) {
                        self.pending_play = None;
                        self.play_collection_tracks(tracks.clone(), Some(uuid.clone()));
                    }
                    if let Some(open) = &mut self.open_playlist {
                        if open.uuid == uuid {
                            open.tracks = tracks;
                            open.loading = false;
                        }
                    }
                }
                Ev::AlbumMeta { id, meta } => self.album_meta_known(id, meta),
                Ev::ArtistPicture { id, picture } => self.artist_picture_known(id, picture),
                Ev::PreloadFailed { track_id } => self.preload_failed(track_id),
                Ev::Info(message) => self.toast(message),
                Ev::Home(sections) => {
                    self.home = sections;
                }
                Ev::Radio { track_id, tracks } if self.in_jam() => {
                    if self.radio_for == Some(track_id) {
                        self.jam_radio(tracks);
                    }
                }
                Ev::Radio { track_id, tracks } => {
                    if self.radio_for == Some(track_id) {
                        let known: HashSet<u64> = self.queue.iter().map(|t| t.id).collect();
                        let from = self.queue.len();
                        let was_shuffled = self.shuffled();
                        self.queue
                            .extend(tracks.into_iter().filter(|t| !known.contains(&t.id)));
                        log::debug!("radio for {track_id}: {} new songs", self.queue.len() - from);
                        if was_shuffled {
                            // the songs already played stay played: the new ones come after the rest
                            self.shuffle_in(from);
                        } else if self.cfg.shuffle {
                            self.rebuild_shuffle(self.queue_index);
                        }
                        // the last song ran out before the answer came: go on with the new ones
                        if self.finished && self.queue.len() > from && self.current.as_ref().is_some_and(|c| c.id == track_id) {
                            self.advance(true);
                        }
                    }
                }
                // an older search that finished late: the newer one counts
                Ev::Search { query, .. } if query != self.last_query => {}
                Ev::Search { results, .. } => {
                    self.search_tab = SearchTab::All;
                    self.results = Some(results);
                    self.search_loading = false;
                }
                Ev::Stream { track_id, info, preload } => self.stream_ready(track_id, info, preload),
                Ev::Image {
                    url,
                    width,
                    height,
                    rgba,
                } => {
                    if url.is_empty() {
                        continue;
                    }
                    // without a window there is nothing to show it in
                    let Some(ctx) = self.egui_ctx.clone() else { continue };
                    self.make_wallpaper(&url, &rgba, width, height);
                    let image = egui::ColorImage::from_rgba_unmultiplied([width, height], &rgba);
                    let texture = ctx.load_texture(&url, image, egui::TextureOptions::LINEAR);
                    self.insert_texture(&url, texture);
                }
                Ev::Artist(page) => {
                    let id = page.artist.id;
                    self.artist_pages.insert(id, *page, 1);
                }
                Ev::ImportStart { job, name, cover, tracks } => {
                    if job == self.import_job {
                        self.import = Some(ImportState {
                            job,
                            title: name,
                            cover,
                            items: tracks
                                .into_iter()
                                .map(|src| ImportItem { src, found: None, sure: false, selected: false, checked: false })
                                .collect(),
                            loaded: true,
                        });
                    }
                }
                Ev::ImportMatch { job, index, track, sure } => {
                    if let Some(state) = self.import.as_mut().filter(|s| s.job == job) {
                        if let Some(item) = state.items.get_mut(index) {
                            item.checked = true;
                            item.sure = sure;
                            item.selected = track.is_some();
                            item.found = track.map(|t| *t);
                        }
                    }
                }
                Ev::Lyrics { track_id, lyrics } => {
                    if self.info_for == Some(track_id) {
                        self.lyrics = Some(lyrics);
                    }
                }
                Ev::Credits { track_id, groups } => {
                    if self.info_for == Some(track_id) {
                        self.credits = Some(groups);
                    }
                }
                Ev::Copy(text) => {
                    if let Some(ctx) = &self.egui_ctx {
                        ctx.copy_text(text);
                    }
                    self.toast("Link copied".into());
                }
                Ev::Open(opened, true) => {
                    // a link typed into the search: show what it points to
                    let mut results = SearchResults::default();
                    match opened {
                        Opened::Track(track) => results.tracks.push(*track),
                        Opened::Album(album) => results.albums.push(*album),
                        Opened::Artist(artist) => results.artists.push(*artist),
                        Opened::Playlist(pl) => results.playlists.push(*pl),
                    }
                    self.search_tab = SearchTab::All;
                    self.results = Some(results);
                    self.search_loading = false;
                    // perform_search already opened the view; a late reply must not
                    // undo Back/Forward navigation in the meantime.
                }
                Ev::SpotifyPlaylist(id) => self.start_import(id),
                Ev::Open(opened, false) => match opened {
                    Opened::Track(track) => self.play_single(*track),
                    Opened::Album(album) => self.open_playlist_from(&album.as_playlist()),
                    Opened::Artist(artist) => self.open_artist(artist.id, Some(*artist)),
                    Opened::Playlist(pl) => self.open_playlist_from(&pl),
                },
                Ev::StreamFailed { track_id, message } => {
                    if self.loading == Some(track_id) {
                        self.playback_failed(&message);
                    }
                }
                Ev::SessionExpired => {
                    if self.user.is_some() {
                        self.logout();
                        self.toast("Your TIDAL session has expired. Please sign in again.".into());
                    }
                }
                Ev::Error(message) => {
                    // (not `self.loading`: an unrelated failure, say of a search, must not drop the
                    // song that is loading right now; a failed stream comes as `StreamFailed`)
                    if self.import.as_ref().is_some_and(|s| !s.loaded) {
                        // reading the playlist failed: leave the import view
                        self.import = None;
                        if self.view == View::Import {
                            self.go_back();
                        }
                    }
                    self.login_busy = false;
                    self.playlists_loading = false;
                    self.search_loading = false;
                    if let Some(open) = &mut self.open_playlist {
                        open.loading = false;
                    }
                    self.toast(message);
                }
            }
        }
    }

    fn handle_audio_events(&mut self) {
        while let Some(ev) = self.audio.try_recv() {
            match ev {
                // A temporarily missing sink must not stop playback or erase the saved choice.
                AudioEv::Devices(devices) => self.devices = devices,
                AudioEv::OutputFailed if self.in_jam() => {
                    self.loading = None;
                    self.preload = None;
                    self.jam_output_failed();
                    self.toast("Audio output stopped. Trying again in a moment.".into());
                }
                AudioEv::OutputFailed => {
                    // A broken output affects the entire queue. Retry this song on Play.
                    self.remember_position();
                    self.resume = self.current.as_ref().map(|t| (t.id, self.position));
                    self.loading = None;
                    self.preload = None;
                    self.finished = true;
                    self.playing = false;
                    self.discord.send(DiscordCmd::SetPlaying { playing: false, position: self.position });
                    self.toast("Audio output stopped. Check the output device and press Play to retry.".into());
                }
                AudioEv::Started {
                    track,
                    duration,
                    quality,
                    auto,
                    fade,
                    playing: engine_playing,
                    start,
                    codec,
                    rate,
                    channels,
                    bits,
                    loudness,
                    out_rate,
                    out_format,
                } => {
                    // a start the user has already skipped past is stale
                    if auto && self.loading.is_some() || !auto && self.loading != Some(track.id) {
                        continue;
                    }
                    let track_id = track.id;
                    self.loading = None;
                    self.stream_failures = 0;
                    if auto {
                        // the engine moved on to the preloaded track by itself
                        if let Some((idx, shuffle_pos, id)) = self.preload.take() {
                            if self.queue.get(idx).map(|t| t.id) == Some(id) {
                                self.queue_index = idx;
                                if let Some(pos) = shuffle_pos {
                                    self.shuffle_pos = pos;
                                }
                            }
                        }
                        // nothing of a jam goes to disk
                        if self.jam.is_none() {
                            self.cfg.last_track = Some((*track).clone());
                            self.cfg.last_source = self.playing_from.clone();
                            self.cfg.last_position = 0.0;
                            self.dirty = true;
                        }
                        self.finished = false;
                    }
                    self.discord_track(&track, &quality);
                    // the cover of the full-screen player floods over as long as the crossfade
                    self.cover_flood_secs = if auto && fade > 0.2 { fade.clamp(0.5, 20.0) } else { 1.4 };
                    self.track_changed = Instant::now();
                    self.current = Some(*track);
                    self.duration = duration;
                    self.position = 0.0;
                    self.position_at = Instant::now();
                    self.now_quality = quality;
                    self.now_format = (rate, channels);
                    self.now_signal = Some(Signal { codec, rate, channels, bits, loudness, out_rate, out_format });
                    // what the engine really does, not what was meant when the load was sent: a
                    // click on play/pause in between must not leave the button the wrong way round
                    self.playing = engine_playing;
                    if !auto && engine_playing != self.autoplay {
                        self.audio.send(AudioCmd::Toggle);
                    }
                    // picking up where the last session stopped: the engine began there already
                    self.start_seek = None;
                    if start > 0.0 {
                        self.position = start;
                        self.position_at = Instant::now();
                        if self.jam.is_none() {
                            self.cfg.last_position = start;
                        }
                    }
                    self.jam_started(track_id, duration, engine_playing, out_rate);
                    self.discord.send(DiscordCmd::SetPlaying {
                        playing: self.playing,
                        position: self.position,
                    });
                    if let Some(track) = &self.current {
                        self.listen.start(track.id, self.position);
                        if self.playing && self.cfg.scrobble_accounts().any() {
                            self.scrobbler.send(ScrobbleCmd::NowPlaying(crate::scrobble::Song::of(track, self.duration)));
                        }
                    }
                }
                AudioEv::Progress { position, duration } => {
                    if self.listen.progress(position, duration) && self.cfg.scrobble_accounts().any() {
                        if let Some(track) = &self.current {
                            let song = crate::scrobble::Song::of(track, duration);
                            self.scrobbler.send(ScrobbleCmd::Scrobble { song, started: self.listen.started() });
                        }
                    }
                    if !self.scrubbing && self.loading.is_none() {
                        self.position = position;
                        self.position_at = Instant::now();
                        // the engine only reports while it plays: the button must say so too (in a
                        // jam it shows the room's state)
                        if !self.playing && !self.finished && self.jam.is_none() {
                            self.playing = true;
                        }
                    }
                    if duration > 0.0 {
                        self.duration = duration;
                    }
                }
                AudioEv::Paused(paused) if self.in_jam() => self.jam_paused(paused),
                AudioEv::Paused(paused) => {
                    self.playing = !paused;
                    self.remember_position();
                    self.discord.send(DiscordCmd::SetPlaying {
                        playing: !paused,
                        position: self.position,
                    });
                }
                AudioEv::PreloadFailed { track_id } => self.preload_failed(track_id),
                AudioEv::Timing { position, audible_at } => self.jam_timing(position, audible_at),
                AudioEv::Buffered { track_id, secs, complete } => self.jam_buffered(track_id, secs, complete),
                // in a jam the room says when a song is over
                AudioEv::Ended if self.in_jam() => self.jam_ended(),
                AudioEv::Ended => {
                    if self.loading.is_none() {
                        self.advance(true);
                    }
                }
                AudioEv::Error(message) => {
                    if self.loading.is_some() {
                        self.playback_failed(&message);
                    } else {
                        self.toast(message);
                    }
                }
            }
        }
    }

    // --------------------------------------------------------------- playback

    /// The audio of a song is found (on the network or on disk): hand it to the engine.
    fn stream_ready(&mut self, track_id: u64, info: crate::model::StreamInfo, preload: bool) {
        if preload {
            if let Some((idx, _, id)) = self.preload {
                if id == track_id {
                    if let Some(track) = self.queue.get(idx).cloned() {
                        self.audio.send(AudioCmd::Preload {
                            loudness: crate::audio::Loudness::from_stream(&info),
                            source: info.source,
                            codec: info.codec,
                            track: Box::new(track),
                            quality: info.audio_quality.unwrap_or_default(),
                        });
                    }
                }
            }
            return;
        }
        // only the latest request counts: quick skips leave older streams behind
        if self.loading != Some(track_id) {
            return;
        }
        let Some(track) = self.current.clone().filter(|t| t.id == track_id) else { return };
        self.audio.send(AudioCmd::Load {
            loudness: crate::audio::Loudness::from_stream(&info),
            source: info.source,
            codec: info.codec,
            track: Box::new(track),
            play: self.autoplay,
            quality: info.audio_quality.unwrap_or_default(),
            start_at: self.start_seek.unwrap_or(0.0),
        });
    }

    /// Downloads: take the worker's news, look up the next songs' streams, and, while offline,
    /// try the connection now and then.
    fn handle_downloads(&mut self) {
        self.downloads.poll();
        if self.user.is_none() {
            return;
        }
        if self.offline {
            if Instant::now() >= self.offline_probe {
                self.offline_probe = Instant::now() + Duration::from_secs(30);
                self.net.send(Cmd::LoadHome);
            }
            return;
        }
        while let Some(track_id) = self.downloads.next_to_resolve() {
            self.net.send(Cmd::ResolveDownload { track_id, quality: self.downloads.quality.clone() });
        }
    }

    /// The track that was to start could not be played: nothing may keep playing under its
    /// title, and an unavailable track should not stop the music, so go on to the next one
    /// (a few times in a row at most, in case the whole connection is down).
    fn playback_failed(&mut self, message: &str) {
        if let Some(id) = self.current.as_ref().map(|t| t.id).filter(|id| self.downloads.is_saved(*id)) {
            if message.contains("damaged") {
                self.downloads.damaged(id);
            }
        }
        self.loading = None;
        self.audio.send(AudioCmd::Halt);
        let title = self.current.as_ref().map_or_default(|t| t.title.clone());
        if self.in_jam() {
            // the room goes on without it here, and on to the next song if nobody can play it
            self.jam_failed();
            self.toast(JAM_UNAVAILABLE.into());
            return;
        }
        self.stream_failures += 1;
        if self.stream_failures <= 3 && self.cfg.repeat != RepeatMode::One && self.nav().next().is_some() {
            self.toast(format!("Can't play “{title}” ({message}), skipping it"));
            self.advance(true);
        } else {
            self.playing = false;
            self.toast(format!("Can't play “{title}”: {message}"));
        }
    }

    fn play_tracks(&mut self, tracks: Vec<Track>, index: usize, source: Option<String>) {
        if tracks.is_empty() {
            return;
        }
        if self.in_jam() {
            return self.jam_play(tracks, index);
        }
        self.playing_from = source;
        if tracks.len() > 1 {
            self.radio_for = None;
        }
        self.queue = tracks;
        self.queue_index = index.min(self.queue.len() - 1);
        if self.cfg.shuffle {
            self.rebuild_shuffle(self.queue_index);
        }
        self.start_current();
    }

    /// Start a whole playlist/album from its beginning, or, with shuffle on,
    /// from a random track.
    fn play_collection_tracks(&mut self, tracks: Vec<Track>, source: Option<String>) {
        let start = if self.shuffle_on() { random_below(tracks.len()) } else { 0 };
        self.play_tracks(tracks, start, source);
    }

    fn set_liked(&mut self, track_id: u64, liked: bool) {
        if liked {
            self.liked_ids.insert(track_id);
        } else {
            self.liked_ids.remove(&track_id);
        }
        self.liked_count = Some(self.liked_ids.len());
        self.net.send(Cmd::SetLiked { track_id, liked });
        if self
            .open_playlist
            .as_ref()
            .is_some_and(|o| o.uuid == LIKED_UUID)
        {
            // refresh the open liked list after the server applied the change
            self.net.send(Cmd::LoadFavorites);
        }
    }

    fn apply_track_action(&mut self, track: Track, action: TrackAction) {
        match action {
            TrackAction::Play => self.play_single(track),
            TrackAction::SetLiked(liked) => self.set_liked(track.id, liked),
            TrackAction::AddToPlaylist { uuid, title } => self.net.send(Cmd::AddToPlaylist {
                uuid,
                title,
                track_id: track.id,
            }),
            TrackAction::Share(target) => {
                self.share_url(format!("https://tidal.com/track/{}", track.id), target);
            }
            TrackAction::OpenArtist(artist) => self.open_artist(artist.id, Some(artist)),
            TrackAction::OpenAlbum(album) => self.open_playlist_from(&album.as_playlist()),
            TrackAction::PlayNext => {
                self.queue_insert(track, true);
                self.toast("Playing next".into());
            }
            TrackAction::AddToQueue => {
                self.queue_insert(track, false);
                self.toast("Added to queue".into());
            }
            TrackAction::Download(true) => {
                self.downloads.keep(crate::download::store::Collection {
                    kind: "tracks".into(),
                    id: "tracks".into(),
                    title: "Songs".into(),
                    cover: None,
                    tracks: vec![track],
                });
                self.toast("Downloading".into());
            }
            TrackAction::RemoveFromPlaylist(index) => self.remove_from_open_playlist(&track, index),
            TrackAction::Download(false) => {
                if self.downloads.forget_track(track.id) {
                    self.toast("It stays downloaded: a downloaded album or playlist holds it".into());
                } else {
                    self.toast("Download removed".into());
                }
            }
        }
    }

    /// Take a song out of the open playlist (one of the user's own): here at once, then on TIDAL.
    fn remove_from_open_playlist(&mut self, track: &Track, index: usize) {
        if self.offline {
            self.toast("You're offline: playlists can't be changed now".into());
            return;
        }
        let Some(open) = self.open_playlist.as_mut().filter(|o| o.tracks.get(index).is_some_and(|t| t.id == track.id)) else {
            return;
        };
        // the same song can be in a playlist more than once: TIDAL is told which of them it is
        let occurrence = open.tracks.iter().take(index).filter(|t| t.id == track.id).count();
        open.tracks.remove(index);
        self.net.send(Cmd::RemoveFromPlaylist { uuid: open.uuid.clone(), title: open.title.clone(), track_id: track.id, occurrence });
    }

    /// Play one track on its own; TIDAL's radio then keeps the music going.
    fn play_single(&mut self, track: Track) {
        if self.in_jam() {
            return self.jam_play(vec![track], 0);
        }
        self.radio_for = Some(track.id);
        self.net.send(Cmd::Radio { track_id: track.id });
        self.play_tracks(vec![track], 0, None);
    }

    /// True when the play order follows `shuffle_order`.
    fn shuffled(&self) -> bool {
        self.cfg.shuffle && self.shuffle_order.len() == self.queue.len()
    }

    /// Indices into `queue` of the tracks that play after the current one.
    fn upcoming(&self) -> Vec<usize> {
        if self.shuffled() {
            self.shuffle_order.iter().skip(self.shuffle_pos + 1).copied().collect()
        } else {
            (self.queue_index + 1..self.queue.len()).collect()
        }
    }

    /// Put a track right after the current one (`next`) or at the end of the queue.
    fn queue_insert(&mut self, track: Track, next: bool) {
        if self.in_jam() {
            return self.jam_insert(vec![track], next);
        }
        if self.queue.is_empty() {
            self.play_single(track);
            return;
        }
        let shuffled = self.shuffled();
        let at = if next { (self.queue_index + 1).min(self.queue.len()) } else { self.queue.len() };
        self.queue.insert(at, track);
        if shuffled {
            for i in &mut self.shuffle_order {
                if *i >= at {
                    *i += 1;
                }
            }
            let pos = if next { self.shuffle_pos + 1 } else { self.shuffle_order.len() };
            self.shuffle_order.insert(pos, at);
        } else if self.cfg.shuffle {
            self.rebuild_shuffle(self.queue_index);
        }
    }

    /// Drop an upcoming track (never the current one).
    fn queue_remove(&mut self, idx: usize) {
        if idx == self.queue_index || idx >= self.queue.len() {
            return;
        }
        if self.in_jam() {
            return self.jam_remove(idx);
        }
        let shuffled = self.shuffled();
        self.queue.remove(idx);
        if idx < self.queue_index {
            self.queue_index -= 1;
        }
        if shuffled {
            if let Some(pos) = self.shuffle_order.iter().position(|&i| i == idx) {
                self.shuffle_order.remove(pos);
                if pos < self.shuffle_pos {
                    self.shuffle_pos -= 1;
                }
            }
            for i in &mut self.shuffle_order {
                if *i > idx {
                    *i -= 1;
                }
            }
        } else if self.cfg.shuffle {
            self.rebuild_shuffle(self.queue_index);
        }
    }

    /// Skip ahead to a track in the queue.
    fn queue_jump(&mut self, idx: usize) {
        if idx >= self.queue.len() {
            return;
        }
        if self.in_jam() {
            return self.jam_jump(idx);
        }
        if self.shuffled() {
            if let Some(pos) = self.shuffle_order.iter().position(|&i| i == idx) {
                self.shuffle_pos = pos;
            }
        }
        self.queue_index = idx;
        self.start_current();
    }

    fn rebuild_shuffle(&mut self, start: usize) {
        let n = self.queue.len();
        let mut order: Vec<usize> = (0..n).collect();
        let seed = clock_seed() ^ (n as u64) << 32;
        shuffle_with(&mut order, seed.wrapping_add(0x9E37_79B9_7F4A_7C15));
        if let Some(p) = order.iter().position(|&x| x == start) {
            order.swap(0, p);
        }
        self.shuffle_order = order;
        self.shuffle_pos = 0;
    }

    /// Songs appended to a shuffled queue (from `from` on) come after the ones still to come, in
    /// an order of their own.
    fn shuffle_in(&mut self, from: usize) {
        let mut fresh: Vec<usize> = (from..self.queue.len()).collect();
        shuffle_with(&mut fresh, clock_seed() ^ (from as u64) << 32);
        self.shuffle_order.extend(fresh);
    }

    /// Autoplay: while the last song of the queue plays, TIDAL's radio of it is fetched, so
    /// similar songs follow without a gap. Once per song, and not while a repeat mode is on.
    fn keep_queue_going(&mut self) {
        if self.in_jam() {
            return self.jam_keep_going();
        }
        if !self.cfg.autoplay_radio || self.offline || self.finished || self.cfg.repeat != RepeatMode::Off {
            return;
        }
        let Some(id) = self.current.as_ref().map(|t| t.id) else { return };
        if self.radio_for == Some(id) || self.nav().next().is_some() {
            return;
        }
        log::debug!("autoplay: the queue ends with {id}, asking for similar songs");
        self.radio_for = Some(id);
        self.net.send(Cmd::Radio { track_id: id });
    }

    fn start_current(&mut self) {
        self.load_current(true);
    }

    /// Loads the current song of the queue; `play`: it starts once ready (else it waits paused).
    fn load_current(&mut self, play: bool) {
        if self.queue.is_empty() {
            return;
        }
        let track = self.queue[self.queue_index].clone();
        // nothing of a jam goes to disk
        if self.jam.is_none() {
            self.cfg.last_track = Some(track.clone());
            self.cfg.last_source = self.playing_from.clone();
            self.cfg.last_position = 0.0;
            self.dirty = true;
        }
        // the song of the last session starts where that session stopped (once)
        self.start_seek = self.resume.take().filter(|(id, _)| *id == track.id).map(|(_, at)| at);
        self.current = Some(track.clone());
        // a song that is picked up again shows its old position while it loads, not 0:00
        self.position = self.start_seek.unwrap_or(0.0);
        self.position_at = Instant::now();
        self.duration = f64::from(track.duration);
        if self.jam.is_none() {
            self.playing = play;
        }
        self.autoplay = play;
        self.finished = false;
        self.preload = None;
        self.loading = Some(track.id);
        // the old song must not play on while the new one loads
        self.audio.send(AudioCmd::Halt);
        if let Some(info) = self.downloads.local(track.id) {
            self.stream_ready(track.id, info, false);
            return;
        }
        if self.offline && self.in_jam() {
            // the room goes on without it here
            self.loading = None;
            self.jam_failed();
            self.toast(JAM_UNAVAILABLE.into());
            return;
        }
        if self.offline {
            // without a connection only saved songs play: go on to the next one there is
            let n = self.queue.len();
            let from = self.queue_index;
            if let Some(i) = (1..n).map(|k| (from + k) % n).find(|&i| self.downloads.playable(self.queue[i].id)) {
                self.queue_index = i;
                self.start_current();
            } else {
                self.loading = None;
                self.playing = false;
                self.toast("You're offline, and no song in the queue is downloaded".into());
            }
            return;
        }
        self.net.send(Cmd::ResolveTrack {
            track_id: track.id,
            preload: false,
        });
    }

    /// Tell Discord about a track. Its texts can use the kind of release, the year and the track
    /// count, which the track itself does not carry: ask for them first (the status waits a
    /// moment for the answer).
    fn discord_track(&mut self, track: &Track, quality: &str) {
        self.discord_quality = quality.to_string();
        // the artist's picture, if the song did not bring it along
        if let Some(artist) = track.artist_list().into_iter().next() {
            if artist.picture.is_none() && artist.id != 0 && !self.artist_pics.contains_key(&artist.id) {
                self.artist_pics.insert(artist.id, None, 1);
                self.net.send(Cmd::ArtistPicture { id: artist.id });
            }
        }
        let Some(album_id) = track.album.as_ref().map(|a| a.id).filter(|id| *id != 0) else {
            self.send_discord_track(track, None);
            return;
        };
        if let Some(meta) = self.album_meta.get(&album_id).cloned() { self.send_discord_track(track, meta.as_ref()) } else {
            if self.album_asked.len() >= METADATA_ENTRIES {
                self.album_asked.clear();
            }
            if self.album_asked.insert(album_id) {
                self.net.send(Cmd::AlbumInfo { id: album_id });
            }
            self.discord_wait = Some((track.id, Instant::now()));
            self.discord.send(DiscordCmd::Hold(true));
        }
    }

    /// What the status's `{variables}` can say about a track.
    fn presence_info(&self, track: &Track, meta: Option<&crate::presence::AlbumMeta>) -> crate::presence::Info {
        let artists = track.artist_list();
        crate::presence::Info {
            title: track.title.clone(),
            artist: track.artist_name(),
            main_artist: artists.first().map_or_default(|a| a.name.clone()),
            album: track.album_title(),
            duration: i64::from(track.duration),
            track_no: track.track_number.unwrap_or(0),
            quality: self.discord_quality.clone(),
            explicit: track.explicit.unwrap_or(false),
            meta: meta.cloned().unwrap_or_default(),
        }
    }

    fn send_discord_track(&self, track: &Track, meta: Option<&crate::presence::AlbumMeta>) {
        self.discord.send(DiscordCmd::Hold(false));
        self.discord.send(DiscordCmd::SetTrack {
            info: self.presence_info(track, meta),
            art_url: track.cover_url(COVER_NOW).unwrap_or_default(),
            artist_url: self.artist_picture(track).unwrap_or_default(),
            url: track
                .url
                .clone()
                .unwrap_or_else(|| format!("https://tidal.com/browse/track/{}", track.id)),
        });
    }

    /// The picture of a song's main artist, as far as it is known.
    fn artist_picture(&self, track: &Track) -> Option<String> {
        let mut artist = track.artist_list().into_iter().next()?;
        if artist.picture.is_none() {
            artist.picture = self.artist_pics.get(&artist.id).cloned().flatten();
        }
        artist.picture_url(320)
    }

    /// An artist's picture arrived: add it to the status if that artist is playing.
    fn artist_picture_known(&mut self, id: u64, picture: Option<String>) {
        let Some(picture) = picture.filter(|p| !p.is_empty()) else {
            // nothing: ask again with the artist's next song
            self.artist_pics.remove(&id);
            return;
        };
        self.artist_pics.insert(id, Some(picture), 1);
        // (a song that still waits for its album's details is sent with the picture anyway)
        if self.discord_wait.is_some() || self.loading.is_some() {
            return;
        }
        if let Some(track) = self.current.clone().filter(|t| t.artist_list().first().map(|a| a.id) == Some(id)) {
            let meta = track.album.as_ref().and_then(|a| self.album_meta.get(&a.id)).cloned().flatten();
            self.send_discord_track(&track, meta.as_ref());
        }
    }

    /// The album's details arrived (or did not): send the waiting song now.
    fn album_meta_known(&mut self, id: u64, meta: Option<crate::presence::AlbumMeta>) {
        let waiting = self.discord_wait.map(|(t, _)| t);
        if let Some(track) = self.current.clone().filter(|t| Some(t.id) == waiting && t.album.as_ref().map(|a| a.id) == Some(id)) {
            self.discord_wait = None;
            self.send_discord_track(&track, meta.as_ref());
        }
        self.album_meta.insert(id, meta, 1);
    }

    /// The track `advance` would pick next, without moving there:
    /// (queue index, shuffle position).
    fn peek_next(&self) -> Option<(usize, Option<usize>)> {
        if self.cfg.repeat == RepeatMode::One {
            return None;
        }
        self.nav().next()
    }

    /// The queue position, for the rules in `nav`.
    fn nav(&self) -> crate::nav::Nav<'_> {
        crate::nav::Nav {
            len: self.queue.len(),
            index: self.queue_index,
            shuffle: self.shuffled().then_some((self.shuffle_order.as_slice(), self.shuffle_pos)),
            repeat: self.cfg.repeat,
        }
    }

    /// The next song could not be fetched ahead of time: try again in a moment, so there is no
    /// gap at the end of this one.
    fn preload_failed(&mut self, track_id: u64) {
        if self.preload.is_some_and(|(_, _, id)| id == track_id) {
            self.preload = None;
            self.preload_retry = Some(Instant::now() + Duration::from_secs(5));
        }
    }

    /// Keep the audio engine's next track in line with the queue, so it can
    /// crossfade or play gaplessly into it.
    fn refresh_preload(&mut self) {
        if self.preload_retry.is_some_and(|at| Instant::now() < at) {
            return;
        }
        if self.current.is_none() || self.finished {
            return;
        }
        let want = if self.in_jam() {
            self.jam_preload_want()
        } else {
            self.peek_next().and_then(|(idx, pos)| self.queue.get(idx).map(|t| (idx, pos, t.id)))
        };
        if want == self.preload {
            return;
        }
        // the same song moved in the queue: it stays preloaded
        if want.is_some_and(|w| self.preload.is_some_and(|p| p.2 == w.2)) {
            self.preload = want;
            return;
        }
        if self.preload.take().is_some() {
            self.audio.send(AudioCmd::ClearPreload);
        }
        // don't fetch while the user is still skipping through tracks
        let remaining = self.duration - self.position;
        let Some((_, _, id)) = want else { return };
        if self.position < 5.0 && remaining > 45.0 {
            return;
        }
        if let Some(info) = self.downloads.local(id) {
            self.preload = want;
            self.stream_ready(id, info, true);
            return;
        }
        if self.offline {
            return;
        }
        self.preload = want;
        self.net.send(Cmd::ResolveTrack {
            track_id: id,
            preload: true,
        });
    }

    fn advance(&mut self, auto: bool) {
        if self.in_jam() {
            // the end of a song comes from the room
            if !auto {
                self.jam_next();
            }
            return;
        }
        if self.queue.is_empty() {
            return;
        }
        if auto && self.cfg.repeat == RepeatMode::One {
            self.start_current();
            return;
        }
        match self.nav().next() {
            Some((i, pos)) => {
                if let Some(pos) = pos {
                    self.shuffle_pos = pos;
                }
                self.queue_index = i;
                self.start_current();
            }
            // the user pressing "next" on the last track: keep playing it
            None if !auto && !self.finished => self.toast("That was the last track in the queue".into()),
            None => self.stop_at_end(),
        }
    }

    /// The song is over and nothing follows: stop (pressing play starts it again).
    fn stop_at_end(&mut self) {
        self.playing = false;
        self.finished = true;
        self.cfg.last_position = 0.0;
        self.dirty = true;
        self.audio.send(AudioCmd::Pause);
        self.discord.send(DiscordCmd::SetPlaying {
            playing: false,
            position: self.position,
        });
    }

    fn previous(&mut self) {
        if self.in_jam() {
            return self.jam_previous();
        }
        if self.queue.is_empty() {
            return;
        }
        // a few seconds in: back to the start of this track first
        if self.position > 3.0 && !self.finished && self.loading.is_none() {
            self.seek(0.0);
            return;
        }
        match self.nav().previous() {
            Some((i, pos)) => {
                if let Some(pos) = pos {
                    self.shuffle_pos = pos;
                }
                self.queue_index = i;
                self.start_current();
            }
            // already at the beginning of the queue: play this track again from its start
            None if self.finished || self.loading.is_some() => self.start_current(),
            None => self.seek(0.0),
        }
    }

    fn toggle_play(&mut self) {
        if self.in_jam() {
            return self.jam_toggle();
        }
        if self.current.is_none() {
            return;
        }
        if self.finished {
            self.start_current();
        } else if self.loading.is_some() {
            // nothing plays yet: only decide whether the song starts once it has loaded
            self.autoplay = !self.autoplay;
            self.playing = self.autoplay;
        } else {
            self.audio.send(AudioCmd::Toggle);
        }
    }

    fn seek(&mut self, pos: f64) {
        if self.in_jam() {
            return self.jam_seek(pos);
        }
        self.position = pos;
        self.position_at = Instant::now();
        self.cfg.last_position = pos;
        self.dirty = true;
        self.sys_dirty = true;
        self.audio.send(AudioCmd::Seek(pos));
        self.discord.send(DiscordCmd::Seek { position: pos });
    }

    fn set_volume(&mut self, vol: f32) {
        let vol = vol.clamp(0.0, 1.0);
        if vol > 0.0 {
            self.unmuted_volume = vol;
        }
        self.cfg.volume = vol;
        self.audio.send(AudioCmd::SetVolume(vol));
        self.touch();
    }

    fn toggle_mute(&mut self) {
        let vol = if self.cfg.volume > 0.0 { 0.0 } else { self.unmuted_volume.max(0.05) };
        self.set_volume(vol);
    }

    /// Jump forwards/backwards in the current track.
    fn seek_by(&mut self, secs: f64) {
        if self.current.is_none() || self.finished || self.duration <= 0.0 {
            return;
        }
        self.seek((self.position + secs).clamp(0.0, (self.duration - 0.5).max(0.0)));
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        use egui::{Key, Modifiers};
        if ctx.wants_keyboard_input() {
            return;
        }
        let pressed = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        if pressed(Modifiers::NONE, Key::Space) {
            self.toggle_play();
        }
        // with Ctrl first, so the plain arrows below don't fire as well
        if pressed(Modifiers::COMMAND, Key::ArrowRight) {
            self.advance(false);
        }
        if pressed(Modifiers::COMMAND, Key::ArrowLeft) {
            self.previous();
        }
        if pressed(Modifiers::COMMAND, Key::F) || pressed(Modifiers::NONE, Key::Slash) {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("search_field")));
        }
        if pressed(Modifiers::NONE, Key::ArrowRight) {
            self.seek_by(10.0);
        }
        if pressed(Modifiers::NONE, Key::ArrowLeft) {
            self.seek_by(-10.0);
        }
        if pressed(Modifiers::NONE, Key::ArrowUp) {
            self.set_volume(self.cfg.volume + 0.05);
        }
        if pressed(Modifiers::NONE, Key::ArrowDown) {
            self.set_volume(self.cfg.volume - 0.05);
        }
        if pressed(Modifiers::NONE, Key::M) {
            self.toggle_mute();
        }
    }

    /// Shuffle on or off (in a jam: for the room).
    fn toggle_shuffle(&mut self) {
        if self.in_jam() {
            return self.jam_shuffle();
        }
        self.cfg.shuffle = !self.cfg.shuffle;
        self.shuffle_changed();
    }

    fn shuffle_changed(&mut self) {
        if self.cfg.shuffle {
            self.rebuild_shuffle(self.queue_index);
        } else {
            self.shuffle_order.clear();
            self.shuffle_pos = 0;
        }
        self.dirty = true;
    }

    fn cycle_repeat(&mut self) {
        self.set_repeat(match self.repeat_mode() {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        });
    }

    /// The repeat mode (in a jam: the room's).
    fn set_repeat(&mut self, mode: RepeatMode) {
        if self.in_jam() {
            return self.jam_repeat(mode);
        }
        self.cfg.repeat = mode;
        self.dirty = true;
    }

    // ------------------------------------------------------------ navigation

    fn current_loc(&self) -> Loc {
        match self.view {
            View::Search => Loc::Search,
            View::Artist => self.current_artist.map_or(Loc::Home, Loc::Artist),
            View::Import => Loc::Import(self.import_job),
            View::Rewind => Loc::Rewind,
            View::Playlists => self
                .open_playlist
                .clone()
                .map_or(Loc::Home, Loc::Playlist),
        }
    }

    fn push_history(&mut self) {
        self.now_open = false;
        self.forward_history.clear();
        let here = self.current_loc();
        self.history.push(here);
        if self.history.len() > 40 {
            self.history.remove(0);
        }
    }

    fn go_back(&mut self) {
        if let Some(loc) = self.history.pop() {
            self.forward_history.push(self.current_loc());
            self.restore_loc(loc);
        }
    }

    fn go_forward(&mut self) {
        if let Some(loc) = self.forward_history.pop() {
            self.history.push(self.current_loc());
            self.restore_loc(loc);
        }
    }

    fn restore_loc(&mut self, loc: Loc) {
        self.now_open = false;
        self.search_pending = None;
        match loc {
            Loc::Search => {
                self.view = View::Search;
                self.open_playlist = None;
            }
            Loc::Artist(id) => {
                self.view = View::Artist;
                self.current_artist = Some(id);
                self.open_playlist = None;
            }
            Loc::Playlist(open) => {
                self.request_collection(&open.uuid);
                self.open_playlist = Some(open);
                self.view = View::Playlists;
            }
            Loc::Import(job) if self.import.as_ref().is_some_and(|state| state.job == job) => {
                self.view = View::Import;
                self.open_playlist = None;
            }
            Loc::Rewind => {
                self.view = View::Rewind;
                self.open_playlist = None;
            }
            Loc::Home | Loc::Import(_) => {
                self.view = View::Playlists;
                self.open_playlist = None;
            }
        }
    }

    fn go_home(&mut self) {
        if self.view != View::Playlists || self.open_playlist.is_some() {
            self.push_history();
        }
        self.restore_loc(Loc::Home);
    }

    fn go_search(&mut self) {
        if self.view != View::Search {
            self.push_history();
        }
        self.now_open = false;
        self.view = View::Search;
        self.open_playlist = None;
    }

    fn open_artist(&mut self, id: u64, hint: Option<Artist>) {
        if self.view == View::Artist && self.current_artist == Some(id) {
            return;
        }
        self.push_history();
        self.open_playlist = None;
        self.view = View::Artist;
        self.current_artist = Some(id);
        self.artist_all_tracks = false;
        if !self.artist_pages.contains_key(&id) {
            // the page as it was last time, at once; the fresh one replaces it when it arrives
            let page = crate::cache::read::<ArtistPage>(&format!("artist-{id}"))
                .unwrap_or_else(|| ArtistPage { artist: hint.unwrap_or(Artist { id, ..Default::default() }), ..Default::default() });
            self.artist_pages.insert(id, page, 1);
        }
        self.net.send(Cmd::LoadArtist { id });
    }

    /// A message from a second instance: a command, an activation token, or a link.
    fn ipc_message(&mut self, text: &str) {
        match text {
            "focus" | "show" => self.show_window(),
            "play-pause" => self.toggle_play(),
            "next" => self.advance(false),
            "previous" => self.previous(),
            "quit" => self.quit(),
            _ => {
                if let Some(token) = text.strip_prefix("activate ") {
                    #[cfg(target_os = "linux")]
                    if crate::activation::valid_token(token) {
                        self.activation_token = Some(token.to_string());
                    }
                    let _ = token;
                    return;
                }
                self.open_external(text);
            }
        }
    }

    /// End the app (after saving where the song was).
    fn quit(&mut self) {
        self.quitting = true;
        if let Some(ctx) = &self.egui_ctx {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Bring the open window to the front with a token from the compositor (Wayland).
    #[cfg_attr(not(target_os = "linux"), allow(clippy::unused_self, reason = "only Wayland needs a token"))]
    fn activate_window(&mut self) {
        #[cfg(target_os = "linux")]
        if let (Some(surface), Some(token)) = (self.surface, self.activation_token.take()) {
            // SAFETY: `surface` is set while the window is open and cleared before it closes
            if let Err(e) = unsafe { crate::activation::activate(surface, &token) } {
                log::debug!("could not activate the window: {e}");
            }
        }
    }

    /// Open a Spotify or TIDAL link (pasted, passed on the command line or
    /// handed over by a second instance).
    fn open_external(&mut self, text: &str) {
        self.show_window();
        let Some(link) = link::parse(text) else { return };
        if link.service == link::Service::Spotify && link.kind == link::Kind::Playlist {
            self.start_import(link.id);
            return;
        }
        if self.user.is_none() {
            self.toast("Please sign in to TIDAL first".into());
            return;
        }
        self.toast("Opening link…".into());
        self.net.send(Cmd::OpenLink { link, show: false });
    }

    /// Copy a link for `tidal_url` on the chosen service (via linkhop for non-TIDAL).
    /// Read a public Spotify playlist and show the import preview.
    fn start_import(&mut self, id: String) {
        if self.user.is_none() {
            self.toast("Please sign in to TIDAL first".into());
            return;
        }
        self.push_history();
        self.import_job += 1;
        self.import = Some(ImportState {
            job: self.import_job,
            cover: None,
            items: Vec::new(),
            loaded: false,
            title: String::new(),
        });
        self.view = View::Import;
        self.search_loading = false;
        self.net.send(Cmd::ImportSpotify { id, job: self.import_job });
    }

    fn share_url(&mut self, tidal_url: String, target: ShareTarget) {
        let target = match target {
            ShareTarget::Tidal => {
                if let Some(ctx) = &self.egui_ctx {
                    ctx.copy_text(tidal_url);
                }
                self.toast("TIDAL link copied".into());
                return;
            }
            ShareTarget::Spotify => "spotify",
            ShareTarget::Youtube => "youtube_music",
            ShareTarget::All => "",
        };
        self.toast("Creating link…".into());
        self.net.send(Cmd::Share { url: tidal_url, target: target.to_string() });
    }

    // ----------------------------------------------------------- misc helpers

    /// Load covers that every view is about to need, before anything is drawn.
    /// A song the pointer has rested on for a moment is made ready to play: its stream address
    /// is fetched and the connection to its CDN opened, which saves about half a second when it
    /// is clicked. Each song at most once a minute; nothing while offline or for saved songs.
    fn prepare_hovered(&mut self, ctx: &egui::Context) {
        let hovered = ctx.data_mut(|d| d.remove_temp::<u64>(egui::Id::new(HOVERED_TRACK)));
        let Some(id) = hovered else {
            self.hover = None;
            return;
        };
        let since = match self.hover {
            Some((h, at)) if h == id => at,
            _ => {
                self.hover = Some((id, Instant::now()));
                ctx.request_repaint_after(HOVER_PREPARE);
                return;
            }
        };
        if since.elapsed() < HOVER_PREPARE {
            ctx.request_repaint_after(HOVER_PREPARE.saturating_sub(since.elapsed()));
            return;
        }
        self.prepared.retain(|(_, at)| at.elapsed() < PREPARED_AGAIN);
        let playing_it = self.current.as_ref().is_some_and(|t| t.id == id) && self.loading.is_none() && !self.finished;
        if self.offline || playing_it || self.downloads.is_saved(id) || self.prepared.iter().any(|(p, _)| *p == id) {
            return;
        }
        if self.prepared.len() >= 16 {
            self.prepared.pop_front();
        }
        self.prepared.push_back((id, Instant::now()));
        self.net.send(Cmd::Prepare { track_id: id });
    }

    fn prefetch_covers(&mut self) {
        let mut urls: Vec<String> = Vec::new();
        urls.extend(self.current.as_ref().and_then(|t| t.cover_url(COVER_NOW)));
        // the next song's covers too: its transition starts the moment it does
        if let Some(next) = self.peek_next().and_then(|(i, _)| self.queue.get(i)) {
            urls.extend(next.cover_url(COVER_NOW));
            if self.now_open {
                urls.extend(next.cover_url(750));
            }
        }
        urls.extend(self.playlists.iter().filter_map(super::model::Playlist::cover_url));
        for (_, list) in &self.home {
            urls.extend(list.iter().filter_map(super::model::Playlist::cover_url));
        }
        if let Some(open) = &self.open_playlist {
            urls.extend(open.cover.clone());
            urls.extend(open.tracks.iter().take(60).filter_map(|t| t.cover_url(COVER_ROW)));
        }
        if self.view == View::Artist {
            if let Some(page) = self.current_artist.and_then(|id| self.artist_pages.get(&id)) {
                urls.extend(page.artist.picture_url(320));
                urls.extend(page.top_tracks.iter().take(10).filter_map(|t| t.cover_url(COVER_ROW)));
                for list in [&page.albums, &page.eps, &page.singles, &page.compilations] {
                    urls.extend(list.iter().take(24).filter_map(|a| a.cover_url(320)));
                }
            }
        }
        for url in urls {
            if self.sync_budget == 0 {
                break;
            }
            self.request_cover(&url);
        }
    }

    /// Where the animated cover of a track comes from, if its album has one.
    #[allow(clippy::unused_self, reason = "the demo build answers from the app's state")]
    fn video_source(&self, track: &Track) -> Option<String> {
        let id = track.album.as_ref()?.video_cover.clone()?;
        #[cfg(debug_assertions)]
        if crate::demo::enabled() {
            return std::env::var("OXYTIDE_DEMO_VIDEO").ok().map(|p| format!("file://{p}"));
        }
        Some(crate::animcover::video_url(&id, 640))
    }

    /// The cover the window background is made from.
    fn wallpaper_url(&self) -> Option<String> {
        self.current.as_ref().and_then(|t| t.cover_url(COVER_NOW))
    }

    /// Blurred backdrop and palette for the current cover (only that one:
    /// every other cover would just waste memory).
    fn make_wallpaper(&mut self, url: &str, rgba: &[u8], width: usize, height: usize) {
        let Some(ctx) = self.egui_ctx.clone() else { return };
        if self.blur_tex.contains_key(url) || self.wallpaper_url().as_deref() != Some(url) {
            return;
        }
        self.palettes.insert(url.to_string(), ui::palette_from_rgba(rgba, width, height), 1);
        let thumb = ui::blur_thumb(rgba, width, height);
        let tex = ctx.load_texture(format!("bg:{url}"), thumb, egui::TextureOptions::LINEAR);
        self.blur_tex.insert(url.to_string(), tex, 1);
    }

    /// The cover may have been loaded before it became the current one: build
    /// its backdrop from the disk cache then.
    fn ensure_wallpaper(&mut self) {
        let Some(url) = self.wallpaper_url() else { return };
        if self.wall_tried.len() > 256 {
            self.wall_tried.clear();
        }
        if self.blur_tex.contains_key(&url) || !self.textures.contains_key(&url) || !self.wall_tried.insert(url.clone()) {
            return;
        }
        if let Some(rgba) = crate::net::cached_cover(&url).and_then(|b| crate::net::decode_cover(&b)) {
            self.make_wallpaper(&url, rgba.as_raw(), rgba.width() as usize, rgba.height() as usize);
        }
    }

    fn request_cover(&mut self, url: &str) {
        let Some(ctx) = self.egui_ctx.clone() else { return };
        if url.is_empty() || self.textures.contains_key(url) {
            return;
        }
        // Covers already on disk are decoded right away (a few per frame) so
        // they are there on the first frame instead of popping in later.
        if self.sync_budget > 0 && self.frame_at.elapsed() < SYNC_DECODE_TIME && !self.requested.contains(url) {
            if let Some(bytes) = crate::net::cached_cover(url) {
                if let Some(rgba) = crate::net::decode_cover(&bytes) {
                    self.sync_budget -= 1;
                    log::trace!("cover decoded in the frame");
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    let pixels = rgba.as_raw();
                    self.make_wallpaper(url, pixels, size[0], size[1]);
                    let image = egui::ColorImage::from_rgba_unmultiplied(size, pixels);
                    let texture = ctx.load_texture(url, image, egui::TextureOptions::LINEAR);
                    self.insert_texture(url, texture);
                    self.requested.insert(url.to_string());
                    ctx.request_repaint();
                    return;
                }
            }
        }
        if self.requested.insert(url.to_string()) {
            log::trace!("cover asked of the network worker");
            self.net.send(Cmd::Image(url.to_string()));
        }
    }

    /// Keep a cover texture; covers that had to make room can be asked for again.
    fn insert_texture(&mut self, url: &str, texture: TextureHandle) {
        let [w, h] = texture.size();
        for dropped in self.textures.insert(url, texture, w * h * 4) {
            // `requested` holds whole addresses: forget every one of that picture
            self.requested.retain(|u| crate::net::picture_key(u) != dropped);
        }
    }

    fn toast(&mut self, message: String) {
        log::info!("{message}");
        self.toast = Some((message, Instant::now()));
    }

    /// A toast that shows a secret (a jam code): the log gets only `logged`.
    fn toast_secret(&mut self, message: String, logged: &str) {
        log::info!("{logged}");
        self.toast = Some((message, Instant::now()));
    }

    /// Look for new versions and install them when asked (or when automatic).
    fn handle_updates(&mut self) {
        let started = *self.update.started.get_or_insert_with(Instant::now);
        let due = match self.update.last_check {
            None => started.elapsed() > Duration::from_secs(4),
            Some(at) => at.elapsed() > Duration::from_hours(6),
        };
        if self.cfg.check_updates && due && self.update.status != UpdateStatus::Checking && update::supported() {
            self.update.last_check = Some(Instant::now());
            self.update.status = UpdateStatus::Checking;
            self.updater.check(false);
        }
        for ev in self.updater.poll() {
            match ev {
                UpdateEv::Checked { manual, result } => {
                    self.update.last_check = Some(Instant::now());
                    match result {
                        Ok(Some(release)) => {
                            let announce = self.update.available.as_ref().map(|r| r.version.clone()) != Some(release.version.clone());
                            self.update.status = UpdateStatus::Idle;
                            let auto = self.cfg.auto_update && release.asset.is_some() && update::cannot_self_update().is_none();
                            if announce {
                                let note = if auto {
                                    format!("Downloading Oxytide {}…", release.version)
                                } else {
                                    format!("Oxytide {} is available – see Settings → System", release.version)
                                };
                                self.toast(note);
                            }
                            self.update.available = Some(release.clone());
                            if auto {
                                self.start_update_install();
                            }
                        }
                        Ok(None) => {
                            self.update.available = None;
                            self.update.status = UpdateStatus::UpToDate;
                            if manual {
                                self.toast(format!("Oxytide {} is up to date", update::VERSION));
                            }
                        }
                        Err(e) => {
                            self.update.status = if manual { UpdateStatus::Failed(e) } else { UpdateStatus::Idle };
                        }
                    }
                }
                UpdateEv::Progress(p) => self.update.status = UpdateStatus::Downloading(p),
                UpdateEv::Installed => {
                    self.update.status = UpdateStatus::Installed;
                    self.toast("Update installed – restart Oxytide to use it".into());
                }
                UpdateEv::InstallFailed(e) => {
                    self.update.status = UpdateStatus::Failed(e.clone());
                    self.toast(format!("Update failed: {e}"));
                }
            }
        }
    }

    /// Keep the overlay server in step with the setting and with what plays.
    fn handle_overlay(&mut self) {
        let features = crate::overlay::Features {
            page: self.cfg.overlay,
            api: self.cfg.overlay_api,
            any_origin: self.cfg.overlay_any_origin,
        };
        self.overlay.apply(features.any(), self.cfg.overlay_port, self.cfg.overlay_lan);
        self.overlay.set_features(features);
        let song = self.current.as_ref().map(|t| crate::overlay::Song {
            now: overlay_brief(t),
            next: self.peek_next().and_then(|(i, _)| self.queue.get(i)).map(overlay_brief),
        });
        self.overlay.set(song, self.playing && !self.finished, self.position);
    }

    fn start_update_install(&mut self) {
        if let Some(asset) = self.update.available.as_ref().and_then(|r| r.asset.clone()) {
            if !matches!(self.update.status, UpdateStatus::Downloading(_) | UpdateStatus::Installed) {
                self.update.status = UpdateStatus::Downloading(0.0);
                self.updater.install(asset);
            }
        }
    }

    /// Media keys, tray and close-to-tray.
    fn handle_system(&mut self) {
        // no answer about the album in time: show the song with what we can tell without it
        if let Some((id, since)) = self.discord_wait {
            if since.elapsed() > Duration::from_millis(2500) {
                self.discord_wait = None;
                if let Some(track) = self.current.clone().filter(|t| t.id == id) {
                    self.send_discord_track(&track, None);
                }
            }
        }

        for event in self.system.poll() {
            match event {
                SysEvent::Play if !self.playing => self.toggle_play(),
                SysEvent::Pause | SysEvent::Stop if self.playing => self.toggle_play(),
                SysEvent::Play | SysEvent::Pause | SysEvent::Stop => {}
                SysEvent::Toggle => self.toggle_play(),
                SysEvent::Next => self.advance(false),
                SysEvent::Previous => self.previous(),
                SysEvent::SeekBy(secs) => self.seek_by(secs),
                SysEvent::SeekTo(pos) => {
                    if self.current.is_some() && !self.finished && self.duration > 0.0 {
                        self.seek(pos.clamp(0.0, (self.duration - 0.5).max(0.0)));
                    }
                }
                SysEvent::Show => self.show_window(),
                SysEvent::ToggleWindow => {
                    // an open window goes to the tray, whether it has the focus or not (a click on
                    // the icon takes the focus away from it first on KDE); a minimised or closed
                    // one comes back
                    let minimized = self.egui_ctx.as_ref().is_some_and(|c| c.input(|i| i.viewport().minimized == Some(true)));
                    if self.window_hidden || self.egui_ctx.is_none() || minimized {
                        self.show_window();
                    } else {
                        self.hide_window();
                    }
                }
                SysEvent::Quit => self.quit(),
                SysEvent::NoTray => self.no_tray = true,
            }
        }

        // keep the desktop's media widgets in step with what plays
        let id = self.current.as_ref().map(|t| t.id);
        let playing = self.playing && !self.finished;
        if self.sys_sent != Some((id, playing)) || self.sys_dirty || self.system.drifted(self.position) {
            if self.sys_sent.map(|(sent, _)| sent) != Some(id) {
                let now = self.current.as_ref().map(|t| NowPlaying {
                    title: t.title.clone(),
                    artist: t.artist_name(),
                    album: t.album_title(),
                    cover_url: t.cover_url(COVER_NOW).unwrap_or_default(),
                    duration: f64::from(t.duration),
                });
                self.system.set_track(now);
            }
            self.system.set_playback(playing, self.position);
            self.sys_sent = Some((id, playing));
            self.sys_dirty = false;
        }
    }

    fn show_window(&mut self) {
        self.window_hidden = false;
        match &self.egui_ctx {
            Some(ctx) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                self.activate_window();
                #[cfg(target_os = "macos")]
                crate::macos::show();
            }
            None => self.window_wanted = true,
        }
    }

    /// Send the window to the tray. Where the window can be shown again as it was (Windows), it is
    /// only hidden; elsewhere it is closed, which also gives back everything it held (textures,
    /// the GPU context), and opened anew when needed.
    fn hide_window(&mut self) {
        self.window_hidden = true;
        self.hidden_at = Instant::now();
        let Some(ctx) = &self.egui_ctx else { return };
        if KEEP_HIDDEN_WINDOW {
            // a hidden app comes back with its window through the Dock, Spotlight and the Finder
            #[cfg(target_os = "macos")]
            crate::macos::hide();
            #[cfg(not(target_os = "macos"))]
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        } else {
            self.closing_to_tray = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// The window's own events: a request to close it, and (Windows) the desktop showing it again.
    fn window_events(&mut self, ctx: &egui::Context) {
        // a window we hid that has the focus again was brought back by the desktop itself
        if self.window_hidden && self.hidden_at.elapsed() > HIDE_SETTLE && ctx.input(|i| i.viewport().focused == Some(true)) {
            self.window_hidden = false;
        }
        if !ctx.input(|i| i.viewport().close_requested()) || self.quitting || self.closing_to_tray {
            return;
        }
        if self.cfg.close_to_tray && self.system.tray_active() && !session_ending() {
            if KEEP_HIDDEN_WINDOW {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            if self.no_tray && !self.cfg.no_tray_noted {
                // no icon to come back through: say once how to get the window back
                self.cfg.no_tray_noted = true;
                self.touch();
                notify("Oxytide keeps playing", "There is no tray icon on this desktop. Start Oxytide again to open its window; the media controls work as before.");
            }
            self.hide_window();
        } else {
            self.quitting = true;
        }
    }

    /// A window was opened for this app.
    pub fn attach(&mut self, cc: &eframe::CreationContext<'_>) {
        ui::apply_theme(&cc.egui_ctx);
        cc.egui_ctx.set_zoom_factor(crate::config::ui_scale(self.cfg.ui_scale));
        let step = crate::config::wheel_step(self.cfg.scroll_speed);
        cc.egui_ctx.options_mut(|o| o.line_scroll_speed = step);
        self.egui_ctx = Some(cc.egui_ctx.clone());
        crate::wake::set_window(Some(cc.egui_ctx.clone()));
        self.system.set_window(cc);
        #[cfg(target_os = "linux")]
        {
            self.surface = crate::activation::Surface::of(cc, cc);
            // a window opened for a second instance comes to the front with its token
            self.activate_window();
        }
        self.window_wanted = false;
        self.window_hidden = false;
        self.closing_to_tray = false;
        self.window_opened = Instant::now();
        self.frame_at = Instant::now();
    }

    /// The window is gone: drop everything that belonged to it.
    pub fn detach(&mut self) {
        #[cfg(target_os = "linux")]
        {
            let surface = self.surface.take();
            if self.closing_to_tray {
                self.closed_surface = surface;
            }
        }
        if !self.closing_to_tray {
            // closed in a way the app did not see coming: that ends it
            self.quitting = true;
        }
        crate::wake::set_window(None);
        self.egui_ctx = None;
        // its textures belong to this window; it comes back with the next one
        self.winamp = None;
        self.textures.clear();
        self.blur_tex.clear();
        self.requested.clear();
        self.wall_tried.clear();
        self.cover_preview = None;
        self.cover3d = crate::cover3d::Cover3d::default();
        self.animated = crate::animcover::Covers::default();
        self.lyrics_view.clear();
        self.remember_position();
        self.maybe_save();
        crate::fsx::trim_heap();
    }

    /// After the window was closed to the tray (`run_native` has returned): take it off the
    /// screen (see `activation::unmap`).
    #[cfg(target_os = "linux")]
    pub fn release_closed_window(&mut self) {
        let Some(surface) = self.closed_surface.take() else { return };
        // SAFETY: called between the return of `run_native` and the next one, for the window
        // that has just closed: winit has not taken its surface down yet.
        if let Err(e) = unsafe { crate::activation::unmap(surface) } {
            log::warn!("could not take the closed window off the screen: {e}");
        }
    }

    /// Should the app end (instead of waiting in the tray)?
    pub fn quitting(&self) -> bool {
        self.quitting
    }

    /// Keep playing without a window until one is wanted (`true`) or the app should end (`false`).
    pub fn run_closed(&mut self) -> bool {
        let mut waiter = crate::wake::Waiter::new();
        loop {
            self.tick();
            if self.quitting {
                return false;
            }
            if self.window_wanted {
                return true;
            }
            // often enough for the next song and the desktop's position display, rarely otherwise
            let busy = self.playing || self.loading.is_some() || self.login_busy || self.import.is_some();
            waiter.wait(if busy { Duration::from_millis(200) } else { Duration::from_secs(2) });
        }
    }

    /// Everything that does not need a window: answers from the network and the audio engine, the
    /// desktop, updates, the overlay, links from other instances, saving.
    /// News from the scrobbling thread: accounts linked or no longer valid.
    fn handle_scrobbling(&mut self) {
        while let Some(ev) = self.scrobbler.try_recv() {
            match ev {
                ScrobbleEv::LastfmOpen(page) => {
                    open_url(&page);
                    self.lastfm_page = Some(page);
                }
                ScrobbleEv::LastfmLinked { user, session } => {
                    self.lastfm_page = None;
                    self.scrobble_note = None;
                    self.cfg.lastfm_user = user;
                    self.cfg.lastfm_session = session;
                    self.touch();
                }
                ScrobbleEv::ListenBrainzLinked { user, token } => {
                    self.listenbrainz_checking = false;
                    self.listenbrainz_input.clear();
                    self.scrobble_note = None;
                    self.cfg.listenbrainz_user = user;
                    self.cfg.listenbrainz_token = token;
                    self.touch();
                }
                ScrobbleEv::LinkFailed(service, why) => {
                    match service {
                        Service::Lastfm => self.lastfm_page = None,
                        Service::ListenBrainz => self.listenbrainz_checking = false,
                    }
                    self.scrobble_note = Some((service, why));
                }
                ScrobbleEv::SignedOut(service) => {
                    let name = match service {
                        Service::Lastfm => {
                            self.cfg.lastfm_user.clear();
                            self.cfg.lastfm_session.clear();
                            "Last.fm"
                        }
                        Service::ListenBrainz => {
                            self.cfg.listenbrainz_user.clear();
                            self.cfg.listenbrainz_token.clear();
                            "ListenBrainz"
                        }
                    };
                    self.touch();
                    self.toast(format!("{name} no longer accepts the sign-in. Connect it again in the settings under Scrobbling."));
                }
            }
        }
    }

    fn tick(&mut self) {
        self.handle_net_events();
        self.handle_audio_events();
        #[cfg(debug_assertions)]
        self.jam_hook();
        self.handle_jam_events();
        self.jam_discord();
        self.jam_follow();
        self.handle_scrobbling();
        self.handle_system();
        self.handle_updates();
        self.handle_overlay();
        self.handle_downloads();
        self.keep_queue_going();
        self.refresh_preload();
        while let Ok(text) = self.link_rx.try_recv() {
            self.ipc_message(&text);
        }
        if crate::wake::quit_requested() && !self.quitting {
            self.quit();
        }
        self.maybe_save();
    }

    /// The app ends: keep where the song was.
    pub fn finish(&mut self) {
        self.remember_position();
        self.cfg.save();
    }

    fn touch(&mut self) {
        self.dirty = true;
    }

    /// Note where in the song we are, so a restart can continue from there.
    fn remember_position(&mut self) {
        if self.current.is_some() && !self.finished && self.loading.is_none() && self.duration > 0.0 && self.jam.is_none() {
            self.cfg.last_position = self.position.clamp(0.0, self.duration);
            self.dirty = true;
        }
        self.position_saved = Instant::now();
    }

    fn maybe_save(&mut self) {
        if self.playing && self.position_saved.elapsed() > Duration::from_secs(8) {
            self.remember_position();
        }
        if self.dirty && self.last_save.elapsed() > Duration::from_millis(900) {
            self.cfg.save();
            self.dirty = false;
            self.last_save = Instant::now();
        }
    }

    fn logout(&mut self) {
        self.jam_leave(None);
        self.cfg.access_token.clear();
        self.cfg.refresh_token.clear();
        self.cfg.user_id = None;
        self.cfg.user_name.clear();
        self.cfg.user_picture.clear();
        self.cfg.last_track = None;
        self.cfg.last_source = None;
        crate::cache::clear();
        self.home.clear();
        self.liked_ids.clear();
        self.liked_count = None;
        self.cfg.save();
        self.dirty = false;
        self.user = None;
        self.history.clear();
        self.forward_history.clear();
        self.playlists.clear();
        self.open_playlist = None;
        self.results = None;
        self.queue.clear();
        self.current = None;
        self.playing = false;
        self.audio.send(AudioCmd::Stop);
        self.discord.send(DiscordCmd::Clear);
        // the network side forgets the tokens too (requests under way can no longer use them)
        self.net.send(Cmd::Logout);
        // saved songs stay (only this account can play them); Settings can delete them
        self.downloads.sign_out(false);
        self.device_code = None;
        self.login_busy = false;
        self.loading = None;
        self.toast("Signed out".into());
    }

    // ------------------------------------------------------------------ draw

    fn header(&mut self, ui: &mut egui::Ui, full: bool) {
        let rect = ui.max_rect();

        // Two equal rounded squares at the ends of the bar. The home button is only
        // up here in the full-screen player; otherwise it lives in the library.
        let size = egui::vec2(HEADER_HEIGHT, HEADER_HEIGHT);
        let home_tile = egui::Rect::from_min_size(rect.left_top(), size);
        let settings_tile = egui::Rect::from_min_size(egui::pos2(rect.right() - size.x, rect.top()), size);

        if self.user.is_some() && full {
            let home = ui.interact(home_tile, egui::Id::new("home_button"), egui::Sense::click());
            pointer_on_hover(&home);
            top_tile(ui, home_tile, home.hovered(), false, icons::HOUSE, 21.0, ui::TEXT, egui::FontFamily::Proportional);
            if home.on_hover_text("Home").clicked() {
                self.go_home();
            }
        }

        if self.user.is_none() {
            return;
        }

        // centre: search
        {
        let width = (rect.width() * 0.42).clamp(300.0, 520.0);
        let center = egui::Rect::from_center_size(rect.center(), egui::vec2(width, rect.height()));
        let mut mid = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(center)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        // One field drawn by hand: egui's own frame is switched off, so the
        // field never shows a second outline when it gets focus.
        let search_id = egui::Id::new("search_field");
        let field = egui::Rect::from_center_size(rect.center(), egui::vec2(width, HEADER_HEIGHT));
        let focused = mid.ctx().memory(|m| m.has_focus(search_id));
        let hovered = mid.rect_contains_pointer(field);
        let border = if focused {
            egui::Stroke::new(1.5_f32, accent())
        } else if hovered {
            egui::Stroke::new(1.0_f32, ui::with_alpha(accent(), 110))
        } else {
            egui::Stroke::new(1.0_f32, ui::EDGE)
        };
        let round = ui::corners(HEADER_HEIGHT);
        let back = mid.interact(field, search_id.with("capsule"), egui::Sense::click());
        mid.painter().rect_filled(field, round, if hovered || focused { CARD_HOVER } else { CARD });
        mid.painter().rect_stroke(field, round, border, egui::StrokeKind::Inside);

        mid.painter().text(
            egui::pos2(field.left() + 20.0, field.center().y),
            egui::Align2::LEFT_CENTER,
            icons::MAGNIFYING_GLASS,
            egui::FontId::proportional(17.0),
            if focused { accent() } else { TEXT_DIM },
        );

        let inner = field.shrink2(egui::vec2(44.0, 0.0));
        let resp = mid.put(
            inner,
            egui::TextEdit::singleline(&mut self.search_query)
                .id(search_id)
                .frame(false)
                .hint_text(RichText::new(SEARCH_HINTS[self.search_hint]).color(TEXT_DIM))
                .horizontal_align(egui::Align::Center)
                .vertical_align(egui::Align::Center)
                .margin(egui::vec2(0.0, 0.0))
                .desired_width(inner.width()),
        );
        if back.clicked() {
            resp.request_focus();
        }
        // clear button
        if !self.search_query.is_empty() {
            let x_rect = egui::Rect::from_center_size(
                egui::pos2(field.right() - 22.0, field.center().y),
                egui::vec2(26.0, 26.0),
            );
            let x = mid.interact(x_rect, search_id.with("clear"), egui::Sense::click());
            pointer_on_hover(&x);
            if x.hovered() {
                mid.painter().circle_filled(x_rect.center(), 12.0, LINE);
            }
            mid.painter().text(
                x_rect.center(),
                egui::Align2::CENTER_CENTER,
                icons::X,
                egui::FontId::proportional(15.0),
                if x.hovered() { ui::TEXT } else { TEXT_DIM },
            );
            if x.on_hover_text("Clear search").clicked() {
                self.search_query.clear();
                self.results = None;
                self.last_query.clear();
                self.search_pending = None;
                resp.request_focus();
            }
        }
        self.recent_dropdown(ui.ctx(), &resp, field);
        if resp.changed() {
            if link::parse(&self.search_query).is_some() {
                // a pasted link is looked up right away instead of waiting for a pause
                self.search_pending = None;
                self.perform_search(false);
            } else {
                self.go_search();
                self.search_pending = Some(Instant::now());
            }
        }
        if resp.lost_focus() && mid.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.search_pending = None;
            self.perform_search(true);
            resp.request_focus();
        }
        }

        // right: settings / account menu
        let resp = ui.interact(settings_tile, egui::Id::new("settings_button"), egui::Sense::click());
        pointer_on_hover(&resp);
        let color = if self.profile_menu_open { accent() } else { ui::TEXT };
        top_tile(ui, settings_tile, resp.hovered(), self.profile_menu_open, icons::GEAR, 21.0, color, egui::FontFamily::Proportional);
        if self.update.available.is_some() || self.rewind_waiting() {
            // a new version is waiting, or the year's Rewind
            let dot = settings_tile.right_top() + egui::vec2(-8.0, 8.0);
            ui.painter().circle_filled(dot, 5.5, ui::panel_solid());
            ui.painter().circle_filled(dot, 4.0, accent());
        }
        if self.rewind_waiting() {
            // the Rewind is there: three rings go out from the button once after the start
            let t = self.window_opened.elapsed().as_secs_f32() - REWIND_CALL_AFTER;
            if (0.0..REWIND_CALL_FOR).contains(&t) {
                let phase = (t / REWIND_CALL_FOR * 3.0).fract();
                let ring = settings_tile.expand(2.0 + phase * 12.0);
                let alpha = ((1.0 - phase) * 200.0) as u8;
                let color = egui::Color32::from_rgba_unmultiplied(accent().r(), accent().g(), accent().b(), alpha);
                ui.painter().rect_stroke(ring, 12.0_f32 + phase * 6.0, egui::Stroke::new(2.0_f32, color), egui::StrokeKind::Outside);
                ui.ctx().request_repaint();
            } else if t < 0.0 {
                ui.ctx().request_repaint_after(Duration::from_secs_f32(-t));
            }
        }
        if resp.on_hover_text("Settings").clicked() {
            self.profile_menu_open = !self.profile_menu_open;
        }
        self.avatar_rect = settings_tile;
    }

    /// Spotify-style profile dropdown anchored below the avatar.
    fn profile_menu(&mut self, ctx: &egui::Context) {
        if !self.profile_menu_open || self.user.is_none() {
            return;
        }
        let Some(user) = self.user.as_ref() else { return };
        let (name, country) = (user.name.clone(), user.country.clone());
        let mut open_settings = false;
        let mut open_rewind = false;
        let mut open_winamp = false;
        let mut logout = false;
        let (mut open_jam, mut start_jam, mut join_jam) = (false, false, false);
        let (in_jam, connecting) = (self.in_jam(), self.jam_connecting());
        let area = egui::Area::new(egui::Id::new("profile_menu"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-ui::GAP, self.avatar_rect.bottom() + 8.0))
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .fill(ui::panel_solid())
                    .corner_radius(egui::CornerRadius::same(14))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(210.0);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.add_space(8.0);
                            ui.vertical(|ui| {
                                ui.label(RichText::new(&name).strong().size(15.0));
                                ui.label(RichText::new(format!("Region {country}")).size(12.0).color(TEXT_DIM));
                            });
                        });
                        ui.add_space(4.0);
                        ui.separator();
                        // the year in review: in December only
                        let (year, month) = today();
                        if month == 12 {
                            let label = format!("Your {year} Rewind");
                            let item = menu_item(ui, icons::SPARKLE, &label);
                            if self.cfg.rewind_seen != year {
                                let dot = egui::pos2(item.rect.right() - 14.0, item.rect.center().y);
                                ui.painter().circle_filled(dot, 4.0, accent());
                            }
                            if item.clicked() {
                                open_rewind = true;
                            }
                        }
                        if in_jam {
                            open_jam = menu_item(ui, icons::USERS_THREE, "Jam").clicked();
                        } else if connecting {
                            ui.add_enabled_ui(false, |ui| menu_item(ui, icons::USERS_THREE, "Connecting to the jam…"));
                        } else {
                            start_jam = menu_item(ui, icons::USERS_THREE, "Start a jam").clicked();
                            join_jam = menu_item(ui, icons::SIGN_IN, "Join a jam").clicked();
                        }
                        if menu_item(ui, icons::GEAR, "Settings").clicked() {
                            open_settings = true;
                        }
                        if menu_item(ui, icons::LIGHTNING, "WinAMP look").clicked() {
                            open_winamp = true;
                        }
                        if menu_item(ui, icons::SIGN_OUT, "Sign out").clicked() {
                            logout = true;
                        }
                    });
            });
        let clicked_away = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer.interact_pos().is_some_and(|p| {
                    !area.response.rect.contains(p) && !self.avatar_rect.contains(p)
                })
        });
        if open_settings {
            // Leave the sound server alone at startup and pick up newly connected devices.
            self.audio.send(AudioCmd::ListDevices);
            self.settings_open = true;
            self.profile_menu_open = false;
        } else if open_winamp {
            self.profile_menu_open = false;
            self.enter_winamp(ctx);
        } else if open_rewind {
            self.profile_menu_open = false;
            self.open_rewind(None);
        } else if logout {
            self.profile_menu_open = false;
            self.logout();
        } else if open_jam {
            self.profile_menu_open = false;
            self.queue_open = true;
            self.jam_tab = true;
        } else if start_jam {
            self.profile_menu_open = false;
            self.dialog = Some(Dialog::JamStart { name: String::new(), server: self.cfg.jam_server().to_string(), direct: self.cfg.jam_direct });
        } else if join_jam {
            self.profile_menu_open = false;
            self.dialog = Some(Dialog::JamJoin { code: String::new(), server: self.cfg.jam_server().to_string(), error: None });
        } else if clicked_away {
            self.profile_menu_open = false;
        }
    }

    /// Left rail: nothing but playlist covers, details on hover.
    /// Left card: liked songs first, then the user's own playlists. Collapsed
    /// it shows only the covers; the button on top slides the names in.
    fn library(&mut self, ui: &mut egui::Ui) {
        let t = self.sidebar_t;
        let mut want_create = false;
        // home, above the library itself
        let at_home = self.view == View::Playlists && self.open_playlist.is_none() && !self.now_open;
        if home_row(ui, at_home, t) {
            self.go_home();
        }
        ui.add_space(2.0);
        let (line, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
        ui.painter().line_segment([line.left_center() + egui::vec2(6.0, 0.0), line.right_center() - egui::vec2(6.0, 0.0)], egui::Stroke::new(1.0_f32, ui::LINE));
        ui.add_space(8.0);

        // One row of round buttons: the chevron always sits in the middle of the
        // collapsed width (under the home button); "New playlist" and the title
        // appear when the library is open.
        let (row, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 36.0), egui::Sense::hover());
        let button = egui::vec2(36.0, 36.0);
        let (icon, tip) = if self.cfg.sidebar_expanded {
            (icons::CARET_DOUBLE_LEFT, "Collapse library")
        } else {
            (icons::CARET_DOUBLE_RIGHT, "Expand library")
        };
        let chevron = egui::Rect::from_center_size(egui::pos2(row.left() + (LIBRARY_COLLAPSED - 16.0) / 2.0, row.center().y), button);
        let toggle = ui::round_icon_button(ui, egui::Id::new("library_toggle"), chevron, icon).on_hover_text(tip).clicked();
        if t > 0.3 {
            let fade = |c: Color32| ui::with_alpha(c, (((t - 0.3) / 0.7).clamp(0.0, 1.0) * 255.0) as u8);
            ui.painter().text(
                egui::pos2(chevron.right() + 10.0, row.center().y),
                egui::Align2::LEFT_CENTER,
                "Your library",
                egui::FontId::proportional(15.0),
                fade(ui::TEXT),
            );
            let plus = egui::Rect::from_center_size(egui::pos2(row.right() - 18.0, row.center().y), button);
            want_create = ui::round_icon_button(ui, egui::Id::new("library_add"), plus, icons::PLUS)
                .on_hover_text("New playlist")
                .clicked();
            if self.downloads.signed_in() {
                let filter = egui::Rect::from_center_size(egui::pos2(row.right() - 58.0, row.center().y), button);
                let (icon, tip) = if self.library_downloads { (icons::X, "Show the whole library") } else { (icons::DOWNLOAD_SIMPLE, "Show only downloads") };
                if ui::round_icon_button(ui, egui::Id::new("library_downloads"), filter, icon).on_hover_text(tip).clicked() {
                    self.library_downloads = !self.library_downloads;
                }
            }
        }
        if toggle {
            self.cfg.sidebar_expanded = !self.cfg.sidebar_expanded;
            self.touch();
        }
        ui.add_space(6.0);

        let all = if self.library_downloads || (self.offline && self.playlists.is_empty()) { self.downloaded_playlists() } else { self.all_playlists() };
        let open_uuid = self.open_playlist.as_ref().map(|o| o.uuid.clone());
        let on_playlists = self.view == View::Playlists;
        let mut want = Vec::new();
        let mut act: Option<(Playlist, PlAction)> = None;
        egui::ScrollArea::vertical()
            .id_salt("library_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for pl in &all {
                    let url = pl.cover_url();
                    let selected = on_playlists && open_uuid.as_deref() == Some(pl.uuid.as_str());
                    let sub = match (pl.uuid == LIKED_UUID, pl.number_of_tracks) {
                        (true, Some(n)) => format!("Playlist · {n} tracks"),
                        (true, None) => "Playlist".to_string(),
                        (false, _) => format!("Playlist · {} tracks", pl.track_count()),
                    };
                    let st = self.card_state(&pl.uuid);
                    if let Some(a) = library_row(
                        ui,
                        &self.textures,
                        pl.uuid == LIKED_UUID,
                        url.as_deref(),
                        &pl.title,
                        &sub,
                        selected,
                        &st,
                        t,
                    ) {
                        act = Some((pl.clone(), a));
                    }
                    if let Some(u) = url {
                        want.push(u);
                    }
                }
                if self.playlists_loading && self.playlists.is_empty() {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_space(10.0);
                        ui.spinner();
                        ui.label(RichText::new("Loading playlists…").color(TEXT_DIM));
                    });
                }
            });
        self.request_all(want);
        if want_create {
            self.dialog = Some(Dialog::Create { text: String::new() });
        }
        if let Some((pl, mut action)) = act {
            // Collapsed sidebar: a click opens, a second click on the *same*
            // playlist plays. (egui's own double click ignores which widget
            // was hit, so quick clicks on two playlists would count.)
            if matches!(action, PlAction::Open) && self.sidebar_t < 0.5 {
                let again = self
                    .lib_click
                    .as_ref()
                    .is_some_and(|(uuid, at)| *uuid == pl.uuid && at.elapsed() < Duration::from_millis(400));
                if again {
                    action = PlAction::Play;
                    self.lib_click = None;
                } else {
                    self.lib_click = Some((pl.uuid.clone(), Instant::now()));
                }
            } else {
                self.lib_click = None;
            }
            self.apply_pl_action(pl, action);
        }
    }

    fn player_bar(&mut self, ui: &mut egui::Ui) {
        let current = self.current.clone();
        if let Some(url) = current.as_ref().and_then(|t| t.cover_url(COVER_NOW)) {
            self.request_cover(&url);
        }

        let mut want_toggle = false;
        let mut want_prev = false;
        let mut want_next = false;
        let mut want_shuffle = false;
        let mut want_repeat = false;
        let mut want_like: Option<(u64, bool)> = None;
        let mut want_artist: Option<Artist> = None;
        let want_queue: bool;
        let mut want_mute = false;
        let mut want_now = false;
        let mut want_jam = false;
        let cover_rect: egui::Rect;
        let mut player_action: Option<(Track, TrackAction)> = None;
        let mut new_volume: Option<f32> = None;

        // three columns: now playing | transport above the seek bar | volume
        let area = ui.max_rect();
        let h = area.height();
        let mid_w = (area.width() * 0.42).clamp(280.0, 560.0);
        let mid_rect = egui::Rect::from_center_size(area.center(), egui::vec2(mid_w, h));
        let left_rect = egui::Rect::from_min_max(area.min, egui::pos2(mid_rect.left() - 16.0, area.bottom()));
        let right_rect = egui::Rect::from_min_max(egui::pos2(mid_rect.right() + 16.0, area.top()), area.max);
        let centered = egui::Layout::left_to_right(egui::Align::Center);
        let column = |ui: &mut egui::Ui, id: &str, rect: egui::Rect, layout: egui::Layout| {
            let mut child = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(rect).layout(layout));
            child.set_clip_rect(rect.expand(2.0).intersect(ui.clip_rect()));
            child
        };

        // left: cover, title, artists, quality
        let mut left = column(ui, "player_left", left_rect, centered);
        let now_resp = current
            .as_ref()
            .map(|_| left.interact(left_rect, egui::Id::new("now_playing"), egui::Sense::click()));
        {
            let ui = &mut left;
            // the old cover stays until the new one is loaded: no empty square in between
            let cover_url = current.as_ref().and_then(|t| t.cover_url(COVER_NOW));
            match &cover_url {
                Some(u) if self.textures.contains_key(u) => self.bar_cover = Some(u.clone()),
                None => self.bar_cover = None,
                _ => {}
            }
            let cover_resp = cover(ui, &self.textures, self.bar_cover.as_deref(), 56.0);
            cover_rect = cover_resp.rect;
            if current.is_some() && ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| cover_rect.contains(p)) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                ui.painter().rect_filled(cover_rect, 8.0, Color32::from_black_alpha(130));
                ui::paint_icon(
                    ui.painter(),
                    cover_rect.center(),
                    icons::ARROWS_OUT_SIMPLE,
                    22.0,
                    Color32::WHITE,
                    egui::FontFamily::Proportional,
                );
            }
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let title = current
                    .as_ref().map_or_else(|| "Nothing playing".to_string(), |t| t.title.clone());
                ui.add(egui::Label::new(RichText::new(title).strong().size(15.0)).truncate());
                if let Some(track) = &current {
                    want_artist = artist_links(ui, &track.artist_list(), 13.0, TEXT_DIM);
                }
                let mut meta = Vec::new();
                match self.cfg.transition {
                    // (a jam plays without one)
                    TransitionMode::Crossfade if !self.in_jam() => meta.push(format!("CROSSFADE {:.1} s", self.cfg.crossfade_secs)),
                    TransitionMode::Crossfade | TransitionMode::Off => {}
                }
                if let Some(n) = self.jam_people() {
                    let text = RichText::new(format!("{}  JAM · {n} LISTENING", icons::USERS_THREE)).size(10.5).color(accent());
                    let jam = ui.add(egui::Label::new(text).sense(egui::Sense::click()).truncate());
                    pointer_on_hover(&jam);
                    want_jam |= jam.on_hover_text("Open the jam").clicked();
                } else if !meta.is_empty() {
                    ui.add(egui::Label::new(RichText::new(meta.join("  ·  ")).size(10.5).color(accent())).truncate());
                }
            });
        }
        if let Some(resp) = &now_resp {
            want_now = resp.clicked() && resp.interact_pointer_pos().is_some_and(|p| cover_rect.contains(p));
        }
        if let (Some(resp), Some(track)) = (now_resp, &current) {
            let ctx = TrackCtx { liked: &self.liked_ids, playlists: &self.playlists, playing: self.playing, bars: self.viz, downloads: &self.downloads, offline: self.offline, remove_at: None };
            let liked = self.liked_ids.contains(&track.id);
            resp.context_menu(|ui| track_menu(ui, track, liked, &ctx, &mut player_action));
        }

        // centre: transport buttons, seek bar underneath
        let mut mid = column(ui, "player_mid", mid_rect, egui::Layout::top_down(egui::Align::Center));
        {
            let ui = &mut mid;
            ui.spacing_mut().item_spacing.y = 2.0;
            let block = 42.0 + 2.0 + 20.0;
            ui.add_space(((h - block) * 0.5).max(0.0));
            ui.allocate_ui_with_layout(egui::vec2(214.0, 42.0), centered, |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let shuffle_on = self.shuffle_on();
                let repeat = self.repeat_mode();
                let shuffle_tip = if shuffle_on { "Shuffle off" } else { "Shuffle on" };
                {
                    want_shuffle = icon_button(ui, Icon::Shuffle, 30.0, shuffle_on).on_hover_text(shuffle_tip).clicked();
                }
                want_prev = icon_button(ui, Icon::Prev, 30.0, false)
                    .on_hover_text(format!("Previous (Ctrl + {})", icons::ARROW_LEFT))
                    .clicked();
                let play_tip = if self.playing { "Pause (Space)" } else { "Play (Space)" };
                want_toggle = play_button(ui, self.playing).on_hover_text(play_tip).clicked();
                want_next = icon_button(ui, Icon::Next, 30.0, false)
                    .on_hover_text(format!("Next (Ctrl + {})", icons::ARROW_RIGHT))
                    .clicked();
                let repeat_tip = match repeat {
                    RepeatMode::Off => "Repeat: off",
                    RepeatMode::All => "Repeat: all",
                    RepeatMode::One => "Repeat: this track",
                };
                {
                    want_repeat = icon_button(
                        ui,
                        Icon::Repeat(repeat == RepeatMode::One),
                        30.0,
                        repeat != RepeatMode::Off,
                    )
                    .on_hover_text(repeat_tip)
                    .clicked();
                }
            });
            ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 20.0), centered, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let time_w = 40.0;
                let shown = if self.scrubbing { self.scrub } else { self.position };
                let time = |ui: &mut egui::Ui, secs: f64, align: egui::Align| {
                    ui.allocate_ui_with_layout(egui::vec2(time_w, 20.0), egui::Layout::left_to_right(egui::Align::Center).with_main_align(align), |ui| {
                        ui.label(RichText::new(format_duration(secs)).size(11.5).color(TEXT_DIM));
                    });
                };
                time(ui, shown, egui::Align::Max);
                let width = (ui.available_width() - time_w - 8.0).max(60.0);
                let mut t = if self.duration > 0.0 { (shown / self.duration).clamp(0.0, 1.0) as f32 } else { 0.0 };
                let resp = thin_slider(ui, &mut t, width);
                if resp.drag_started() {
                    self.scrubbing = true;
                }
                if resp.changed() {
                    self.scrub = f64::from(t) * self.duration;
                }
                if resp.drag_stopped() {
                    self.scrubbing = false;
                    self.seek(self.scrub.clamp(0.0, self.duration.max(0.0)));
                } else if resp.clicked() {
                    self.seek(self.scrub.clamp(0.0, self.duration.max(0.0)));
                }
                time(ui, self.duration, egui::Align::Min);
            });
        }

        // right: like, volume, queue
        let mut right = column(ui, "player_right", right_rect, egui::Layout::right_to_left(egui::Align::Center));
        {
            let ui = &mut right;
            ui.spacing_mut().item_spacing.x = 6.0;
            want_queue = icon_button(ui, Icon::Queue, 30.0, self.queue_open).on_hover_text("Queue").clicked();
            ui.add_space(2.0);
            {
            let mut vol = self.cfg.volume;
            let slider_w = (ui.available_width() - 80.0).clamp(50.0, 120.0);
            let slider = thin_slider(ui, &mut vol, slider_w)
                .on_hover_text(format!("{} %", (self.cfg.volume * 100.0).round() as i32));
            if slider.changed() {
                new_volume = Some(vol);
            }
            // mouse wheel over the slider changes the volume too
            if slider.hovered() {
                let dy = ui.input(|i| i.raw_scroll_delta.y);
                if dy != 0.0 {
                    new_volume = Some((vol + dy.signum() * 0.03).clamp(0.0, 1.0));
                }
            }
            let speaker = match self.cfg.volume {
                v if v <= 0.0 => icons::SPEAKER_X,
                v if v < 0.5 => icons::SPEAKER_LOW,
                _ => icons::SPEAKER_HIGH,
            };
            let mute_tip = if self.cfg.volume <= 0.0 { "Unmute (M)" } else { "Mute (M)" };
            let speaker = ui
                .add(egui::Label::new(RichText::new(speaker).size(18.0).color(TEXT_DIM)).sense(egui::Sense::click()))
                .on_hover_text(mute_tip);
            pointer_on_hover(&speaker);
            want_mute |= speaker.clicked();
            }
            ui.add_space(6.0);
            let cur_id = current.as_ref().map(|t| t.id);
            let liked = cur_id.is_some_and(|id| self.liked_ids.contains(&id));
            if ui::heart_button(ui, liked, 18.0, cur_id.is_some()).clicked() {
                want_like = cur_id.map(|id| (id, !liked));
            }
        }

        if want_toggle {
            self.toggle_play();
        }
        if want_prev {
            self.previous();
        }
        if want_next {
            self.advance(false);
        }
        if want_shuffle {
            self.toggle_shuffle();
        }
        if want_repeat {
            self.cycle_repeat();
        }
        if let Some(vol) = new_volume {
            self.set_volume(vol);
        }
        if let Some((id, liked)) = want_like {
            self.set_liked(id, liked);
        }
        if want_queue {
            self.queue_open = !self.queue_open;
        }
        if want_mute {
            self.toggle_mute();
        }
        if want_now {
            self.now_open = !self.now_open;
        }
        if want_jam {
            self.queue_open = true;
            self.jam_tab = true;
        }
        if let Some((track, action)) = player_action {
            self.apply_track_action(track, action);
        }
        if let Some(artist) = want_artist {
            self.open_artist(artist.id, Some(artist));
        }
    }

    // ------------------------------------------------------------- view: search

    /// Recent searches drop down under the search field while it is focused
    /// and empty. It stays open while the pointer moves into it.
    fn recent_dropdown(&mut self, ctx: &egui::Context, field_resp: &egui::Response, field: egui::Rect) {
        if field_resp.has_focus() && self.search_query.is_empty() {
            self.search_popup = true;
        }
        let pressed_outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !field.contains(p) && !self.search_popup_rect.contains(p))
        });
        if !self.search_query.is_empty() || pressed_outside || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.search_popup = false;
        }
        if !self.search_popup || self.cfg.recent_searches.is_empty() {
            self.search_popup_rect = egui::Rect::NOTHING;
            return;
        }

        let recent = self.cfg.recent_searches.clone();
        let mut pick: Option<String> = None;
        let mut remove: Option<String> = None;
        let mut clear = false;
        let area = egui::Area::new(egui::Id::new("recent_searches"))
            .order(egui::Order::Foreground)
            .fixed_pos(field.left_bottom() + egui::vec2(0.0, 8.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(ui::panel_solid())
                    .stroke(egui::Stroke::new(1.0_f32, ui::EDGE))
                    .corner_radius(egui::CornerRadius::same(16))
                    .inner_margin(egui::Margin::same(8))
                    .shadow(ui.visuals().popup_shadow)
                    .show(ui, |ui| {
                        ui.set_width(field.width() - 16.0);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.horizontal(|ui| {
                            ui.add_space(8.0);
                            ui.label(RichText::new("Recent searches").size(12.0).color(TEXT_DIM));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                let all = ui.add(
                                    egui::Label::new(RichText::new("Clear all").size(12.0).color(TEXT_DIM))
                                        .sense(egui::Sense::click()),
                                );
                                pointer_on_hover(&all);
                                clear = all.clicked();
                            });
                        });
                        ui.add_space(4.0);
                        for q in recent.iter().take(8) {
                            let (row, resp) =
                                ui.allocate_exact_size(egui::vec2(ui.available_width(), 36.0), egui::Sense::click());
                            pointer_on_hover(&resp);
                            let hovered = ui.rect_contains_pointer(row);
                            if hovered {
                                ui.painter().rect_filled(row, 10.0, CARD_HOVER);
                            }
                            let mid = row.center().y;
                            ui::paint_icon(
                                ui.painter(),
                                egui::pos2(row.left() + 20.0, mid),
                                icons::CLOCK_COUNTER_CLOCKWISE,
                                16.0,
                                TEXT_DIM,
                                egui::FontFamily::Proportional,
                            );
                            let text = ui.painter().layout_no_wrap(
                                ellipsize(q, 48),
                                egui::FontId::proportional(14.0),
                                ui::TEXT,
                            );
                            ui.painter().galley(egui::pos2(row.left() + 40.0, mid - text.size().y * 0.5), text, ui::TEXT);
                            let x_rect = egui::Rect::from_center_size(egui::pos2(row.right() - 18.0, mid), egui::vec2(26.0, 26.0));
                            let x = ui.interact(x_rect, resp.id.with("remove"), egui::Sense::click());
                            if hovered || x.hovered() {
                                pointer_on_hover(&x);
                                let color = if x.hovered() { ui::TEXT } else { TEXT_DIM };
                                ui::paint_icon(ui.painter(), x_rect.center(), icons::X, 14.0, color, egui::FontFamily::Proportional);
                            }
                            if x.clicked() {
                                remove = Some(q.clone());
                            } else if resp.clicked() {
                                pick = Some(q.clone());
                            }
                        }
                    });
            });
        self.search_popup_rect = area.response.rect;

        if clear {
            self.cfg.recent_searches.clear();
            self.search_popup = false;
            self.touch();
        }
        if let Some(q) = remove {
            self.cfg.recent_searches.retain(|r| r != &q);
            self.touch();
        }
        if let Some(q) = pick {
            self.search_popup = false;
            self.search_query = q;
            self.perform_search(true);
        }
    }

    fn perform_search(&mut self, remember: bool) {
        let query = self.search_query.trim().to_string();
        if query.is_empty() {
            self.results = None;
            self.search_loading = false;
            self.last_query.clear();
            return;
        }
        self.search_loading = true;
        self.go_search();
        if let Some(link) = link::parse(&query) {
            if link.service == link::Service::Spotify && link.kind == link::Kind::Playlist {
                self.last_query = query;
                self.start_import(link.id);
                return;
            }
            // a pasted Spotify/TIDAL/YouTube/linkhop link: look up the song it points to
            self.last_query = query;
            self.net.send(Cmd::OpenLink { link, show: true });
            return;
        }
        if remember {
            self.cfg.recent_searches.retain(|q| q != &query);
            self.cfg.recent_searches.insert(0, query.clone());
            self.cfg.recent_searches.truncate(10);
            self.dirty = true;
        }
        self.last_query = query.clone();
        self.net.send(Cmd::Search(query));
    }

    /// Search-as-you-type: fire once the user paused typing.
    fn auto_search(&mut self, ctx: &egui::Context) {
        let Some(at) = self.search_pending else { return };
        let wait = Duration::from_millis(350);
        let left = wait.saturating_sub(at.elapsed());
        if !left.is_zero() {
            ctx.request_repaint_after(left);
            return;
        }
        self.search_pending = None;
        if self.search_query.trim() != self.last_query {
            self.perform_search(false);
        }
    }

    fn search_view(&mut self, ui: &mut egui::Ui) {
        ui.heading("Search");
        ui.add_space(4.0);

        if self.search_loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Searching…");
            });
        }

        if self.results.is_none() && !self.search_loading {
            ui.add_space(24.0);
            ui.label(
                RichText::new("Search for tracks, albums, artists or playlists – or paste a TIDAL, Spotify, YouTube or linkhop link.")
                    .color(TEXT_DIM),
            );
        }

        let Some(results) = self.results.clone() else {
            return;
        };
        if results.is_empty() {
            ui.add_space(16.0);
            ui.label(RichText::new("No results.").color(TEXT_DIM));
            return;
        }

        // tabs
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            for (tab, label, count) in [
                (SearchTab::All, "All", usize::MAX),
                (SearchTab::Tracks, "Tracks", results.tracks.len()),
                (SearchTab::Albums, "Albums", results.albums.len()),
                (SearchTab::Artists, "Artists", results.artists.len()),
                (SearchTab::Playlists, "Playlists", results.playlists.len()),
            ] {
                if count == 0 {
                    continue;
                }
                if pill(ui, label, self.search_tab == tab, 22.0 + label.chars().count() as f32 * 8.0)
                    .clicked()
                {
                    self.search_tab = tab;
                }
            }
        });
        ui.add_space(10.0);

        let tab = self.search_tab;
        let all = tab == SearchTab::All;
        let mut play_single: Option<Track> = None;
        let mut menu_action: Option<(Track, TrackAction)> = None;
        let mut act: Option<(Playlist, PlAction)> = None;
        let mut want = Vec::new();
        let current_id = self.current.as_ref().map(|t| t.id);

        if (all || tab == SearchTab::Tracks) && !results.tracks.is_empty() {
            ui.label(RichText::new("Tracks").strong().size(18.0));
            ui.add_space(4.0);
            let limit = if all { 5 } else { results.tracks.len() };
            for (i, track) in results.tracks.iter().take(limit).enumerate() {
                let is_current = current_id == Some(track.id);
                let ctx = TrackCtx { liked: &self.liked_ids, playlists: &self.playlists, playing: self.playing, bars: self.viz, downloads: &self.downloads, offline: self.offline, remove_at: None };
                let resp = track_row(ui, &self.textures, i + 1, track, is_current, &mut want, &ctx, &mut menu_action);
                if resp.clicked() {
                    play_single = Some(track.clone());
                }
            }
            ui.add_space(14.0);
        }

        if (all || tab == SearchTab::Albums) && !results.albums.is_empty() {
            ui.label(RichText::new("Albums").strong().size(18.0));
            ui.add_space(4.0);
            let limit = if all { 6 } else { results.albums.len() };
            ui.horizontal_wrapped(|ui| {
                for album in results.albums.iter().take(limit) {
                    let url = album.cover_url(320);
                    let sub = album.artist_names();
                    let pl = album.as_playlist();
                    let st = self.card_state(&pl.uuid);
                    if let Some(a) = media_card(ui, &self.textures, url.as_deref(), false, false, &album.title, &sub, &st) {
                        act = Some((pl, a));
                    }
                    if let Some(u) = url {
                        want.push(u);
                    }
                }
            });
            ui.add_space(14.0);
        }

        if (all || tab == SearchTab::Artists) && !results.artists.is_empty() {
            ui.label(RichText::new("Artists").strong().size(18.0));
            ui.add_space(4.0);
            let limit = if all { 6 } else { results.artists.len() };
            ui.horizontal_wrapped(|ui| {
                for artist in results.artists.iter().take(limit) {
                    let url = artist.picture_url(320);
                    let pl = Playlist {
                        uuid: format!("artist:{}", artist.id),
                        title: format!("{} · Top tracks", artist.name),
                        square_image: url.clone(),
                        creator: Some(crate::model::PlaylistCreator {
                            id: None,
                            name: Some(artist.name.clone()),
                        }),
                        ..Default::default()
                    };
                    let st = self.card_state(&pl.uuid);
                    if let Some(a) = media_card(ui, &self.textures, url.as_deref(), false, true, &artist.name, "Artists", &st) {
                        act = Some((pl, a));
                    }
                    if let Some(u) = url {
                        want.push(u);
                    }
                }
            });
            ui.add_space(14.0);
        }

        if (all || tab == SearchTab::Playlists) && !results.playlists.is_empty() {
            ui.label(RichText::new("Playlists").strong().size(18.0));
            ui.add_space(4.0);
            let limit = if all { 6 } else { results.playlists.len() };
            ui.horizontal_wrapped(|ui| {
                for pl in results.playlists.iter().take(limit) {
                    let url = pl.cover_url();
                    let sub = format!("{} tracks", pl.track_count());
                    let st = self.card_state(&pl.uuid);
                    if let Some(a) = media_card(ui, &self.textures, url.as_deref(), false, false, &pl.title, &sub, &st) {
                        act = Some((pl.clone(), a));
                    }
                    if let Some(u) = url {
                        want.push(u);
                    }
                }
            });
        }

        self.request_all(want);
        if let Some((track, action)) = menu_action {
            self.apply_track_action(track, action);
        } else if let Some(track) = play_single {
            self.play_single(track);
        }
        if let Some((pl, action)) = act {
            self.apply_pl_action(pl, action);
        }
    }

    // ---------------------------------------------------------- view: library

    fn playlists_view(&mut self, ui: &mut egui::Ui) {
        if self.open_playlist.is_some() {
            self.open_playlist_view(ui);
            return;
        }

        ui.horizontal(|ui| {
            ui.heading("Home");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if action_button(ui, icons::ARROW_CLOCKWISE, "Refresh", false).clicked() {
                    self.playlists_loading = true;
                    self.net.send(Cmd::LoadUser);
                }
            });
        });
        ui.add_space(6.0);

        let mine = ("Your playlists".to_string(), self.all_playlists());
        let mut sections: Vec<(String, Vec<Playlist>)> = Vec::new();
        let (mixes, rest): (Vec<_>, Vec<_>) = self
            .home
            .iter()
            .cloned()
            .partition(|(_, list)| list.first().is_some_and(|p| p.uuid.starts_with("mix:")));
        sections.extend(mixes);
        sections.push(mine);
        sections.extend(rest);

        let mut want = Vec::new();
        let mut act: Option<(Playlist, PlAction)> = None;
        for (title, list) in &sections {
            ui.add_space(8.0);
            ui.label(RichText::new(title).strong().size(20.0));
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for pl in list {
                    let url = pl.cover_url();
                    let sub = match (&pl.description, &pl.creator) {
                        _ if pl.uuid == LIKED_UUID => "Your favorites".to_string(),
                        (Some(d), _) if pl.uuid.starts_with("mix:") => d.clone(),
                        (_, Some(c)) => c.name.clone().unwrap_or_default(),
                        _ => String::new(),
                    };
                    let st = self.card_state(&pl.uuid);
                    if let Some(a) = media_card(
                        ui,
                        &self.textures,
                        url.as_deref(),
                        pl.uuid == LIKED_UUID,
                        false,
                        &pl.title,
                        &sub,
                        &st,
                    ) {
                        act = Some((pl.clone(), a));
                    }
                    if let Some(u) = url {
                        want.push(u);
                    }
                }
            });
        }
        if self.playlists_loading && self.playlists.is_empty() {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Loading playlists…");
            });
        }
        self.request_all(want);
        if let Some((pl, action)) = act {
            self.apply_pl_action(pl, action);
        }
    }

    fn all_playlists(&self) -> Vec<Playlist> {
        let mut all = vec![Playlist {
            uuid: LIKED_UUID.to_string(),
            title: "Liked Songs".to_string(),
            number_of_tracks: self.liked_count.map(|n| n as u32),
            creator: Some(crate::model::PlaylistCreator {
                id: None,
                name: self.user.as_ref().map(|u| u.name.clone()),
            }),
            ..Default::default()
        }];
        all.extend(self.playlists.iter().cloned());
        all
    }

    /// The downloaded albums and playlists, as library entries.
    fn downloaded_playlists(&self) -> Vec<Playlist> {
        self.downloads
            .collections()
            .iter()
            .filter(|c| c.kind != "tracks")
            .map(|c| Playlist {
                uuid: c.id.clone(),
                title: if c.kind == "liked" { "Liked Songs".into() } else { c.title.clone() },
                square_image: c.cover.clone(),
                number_of_tracks: Some(u32::try_from(c.tracks.len()).unwrap_or(u32::MAX)),
                ..Default::default()
            })
            .collect()
    }

    fn request_collection(&self, uuid: &str) {
        if uuid == LIKED_UUID {
            self.net.send(Cmd::LoadFavorites);
        } else {
            self.net.send(Cmd::LoadPlaylist { uuid: uuid.to_string() });
        }
    }

    /// Start (or pause/resume) a whole playlist, album or mix.
    fn play_collection(&mut self, pl: &Playlist) {
        if self.playing_from.as_deref() == Some(pl.uuid.as_str()) {
            self.toggle_play();
            return;
        }
        if let Some(tracks) = crate::cache::read::<Vec<Track>>(&format!("tracks-{}", pl.uuid))
            .or_else(|| self.downloads.collection(collection_kind(&pl.uuid), &pl.uuid).map(|c| c.tracks.clone()))
        {
            if !tracks.is_empty() {
                self.play_collection_tracks(tracks, Some(pl.uuid.clone()));
                return;
            }
        }
        self.pending_play = Some(pl.uuid.clone());
        self.request_collection(&pl.uuid);
    }

    fn apply_pl_action(&mut self, pl: Playlist, action: PlAction) {
        match action {
            PlAction::Open => match pl.uuid.strip_prefix("artist:").and_then(|id| id.parse().ok()) {
                Some(id) => {
                    let name = pl.creator.and_then(|c| c.name).unwrap_or_default();
                    self.open_artist(id, Some(Artist { id, name, picture: None }));
                }
                None => self.open_playlist_from(&pl),
            },
            PlAction::Share(target) => {
                if let Some((kind, id)) = pl.uuid.split_once(':') {
                    self.share_url(format!("https://tidal.com/{kind}/{id}"), target);
                }
            }
            PlAction::Play => self.play_collection(&pl),
            PlAction::Edit => {
                self.cover_preview = None;
                let current = pl.cover_url();
                self.dialog = Some(Dialog::Edit {
                    uuid: pl.uuid,
                    title: pl.title.clone(),
                    description: pl.description.clone().unwrap_or_default(),
                    cover: None,
                    current,
                    remove: false,
                });
            }
            PlAction::Delete => {
                self.dialog = Some(Dialog::Delete { uuid: pl.uuid, title: pl.title });
            }
        }
    }

    fn dialog_ui(&mut self, ctx: &egui::Context) {
        // an image picked in the file dialog
        if let Some(path) = self.cover_pick.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.cover_pick = None;
            if let Some(Dialog::Edit { cover, remove, .. }) = &mut self.dialog {
                *remove = false;
                self.cover_preview = std::fs::read(&path)
                    .ok()
                    .and_then(|bytes| image::load_from_memory(&bytes).ok())
                    .map(|img| {
                        let img = img.thumbnail(256, 256).to_rgba8();
                        let size = [img.width() as usize, img.height() as usize];
                        ctx.load_texture("cover_preview", egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()), egui::TextureOptions::default())
                    });
                *cover = Some(path);
            }
        }
        let Some(dialog) = self.dialog.take() else { return };
        let frame = ui::card().fill(ui::panel_solid()).inner_margin(egui::Margin::same(20));
        let mut keep: Option<Dialog> = None;
        let mut confirm: Option<Dialog> = None;
        let mut jam_done = None;
        let modal = egui::Modal::new(egui::Id::new("dialog_modal"))
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(360.0);
                match dialog {
                    Dialog::Edit { uuid, mut title, mut description, mut cover, current, mut remove } => {
                        ui.heading("Edit playlist");
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            // the new image if one is chosen, otherwise what the playlist shows now
                            let (rect, resp) = ui.allocate_exact_size(egui::vec2(96.0, 96.0), egui::Sense::click());
                            pointer_on_hover(&resp);
                            let shown = match (&self.cover_preview, &cover) {
                                (Some(tex), Some(_)) => Some(tex.id()),
                                _ if remove => None,
                                _ => current.as_deref().and_then(|u| self.textures.get(u)).map(eframe::egui::TextureHandle::id),
                            };
                            if let Some(id) = shown {
                                egui::Image::new(egui::load::SizedTexture::new(id, rect.size()))
                                    .corner_radius(10.0)
                                    .paint_at(ui, rect);
                            } else {
                                ui.painter().rect_filled(rect, 10.0, CARD_HOVER);
                                ui::paint_icon(ui.painter(), rect.center(), icons::IMAGE, 30.0, TEXT_DIM, egui::FontFamily::Proportional);
                            }
                            if resp.hovered() {
                                ui.painter().rect_filled(rect, 10.0, Color32::from_black_alpha(90));
                                ui::paint_icon(ui.painter(), rect.center(), icons::PENCIL_SIMPLE, 24.0, Color32::WHITE, egui::FontFamily::Proportional);
                            }
                            let mut pick = resp.on_hover_text("Choose a cover image").clicked();
                            ui.vertical(|ui| {
                                ui.label(RichText::new("Cover").size(12.0).color(TEXT_DIM));
                                if let Some(name) = cover.as_ref().and_then(|p| p.file_name()) {
                                    ui.label(RichText::new(ellipsize(&name.to_string_lossy(), 30)).size(13.0));
                                } else if remove {
                                    ui.label(RichText::new("The custom cover will be removed").size(13.0).color(ui::WARN));
                                }
                                ui.add_space(2.0);
                                pick |= ui.button(format!("{}  Choose image…", icons::IMAGE)).clicked();
                                if (current.is_some() || cover.is_some())
                                    && !remove
                                    && ui.button(format!("{}  Remove custom cover", icons::TRASH)).clicked()
                                {
                                    remove = true;
                                    cover = None;
                                    self.cover_preview = None;
                                }
                                if remove && ui.button("Undo").clicked() {
                                    remove = false;
                                }
                            });
                            if pick && self.cover_pick.is_none() {
                                let (tx, rx) = std::sync::mpsc::channel();
                                self.cover_pick = Some(rx);
                                let ctx = ui.ctx().clone();
                                std::thread::spawn(move || {
                                    // the Linux portal dialog needs a Tokio runtime
                                    let picked = tokio::runtime::Builder::new_current_thread()
                                        .enable_all()
                                        .build()
                                        .ok()
                                        .and_then(|rt| {
                                            rt.block_on(
                                                rfd::AsyncFileDialog::new()
                                                    .add_filter("Images (PNG, JPEG)", &["png", "jpg", "jpeg"])
                                                    .set_title("Choose a playlist cover")
                                                    .pick_file(),
                                            )
                                        });
                                    if let Some(file) = picked {
                                        let _ = tx.send(file.path().to_path_buf());
                                    }
                                    ctx.request_repaint();
                                });
                            }
                        });
                        ui.add_space(8.0);
                        ui.label(RichText::new("Title").size(12.0).color(TEXT_DIM));
                        ui::glass_input(ui, egui::Id::new("edit_title"), &mut title, "", f32::INFINITY, 1, 15.0);
                        ui.add_space(6.0);
                        ui.label(RichText::new("Description").size(12.0).color(TEXT_DIM));
                        ui::glass_input(ui, egui::Id::new("edit_description"), &mut description, "What is this playlist about?", f32::INFINITY, 4, 14.5);
                        ui.add_space(10.0);
                        let ok = !title.trim().is_empty();
                        let (mut done, mut cancel) = (false, false);
                        ui.horizontal(|ui| {
                            done = ui.add_enabled(ok, egui::Button::new("Save")).clicked();
                            cancel = ui.button("Cancel").clicked();
                        });
                        if done && ok {
                            confirm = Some(Dialog::Edit { uuid, title, description, cover, current, remove });
                        } else if !cancel {
                            keep = Some(Dialog::Edit { uuid, title, description, cover, current, remove });
                        }
                    }
                    Dialog::Create { mut text } => {
                        ui.heading("New playlist");
                        ui.add_space(8.0);
                        let resp = ui::glass_input(ui, egui::Id::new("create_name"), &mut text, "Playlist name", f32::INFINITY, 1, 15.0);
                        if !resp.has_focus() && !resp.lost_focus() {
                            resp.request_focus();
                        }
                        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        ui.add_space(10.0);
                        let ok = !text.trim().is_empty();
                        let (mut done, mut cancel) = (false, false);
                        ui.horizontal(|ui| {
                            done = ui.add_enabled(ok, egui::Button::new("Create")).clicked();
                            cancel = ui.button("Cancel").clicked();
                        });
                        if (done || enter) && ok {
                            confirm = Some(Dialog::Create { text });
                        } else if !cancel {
                            keep = Some(Dialog::Create { text });
                        }
                    }
                    Dialog::Delete { uuid, title } => {
                        ui.heading("Delete playlist?");
                        ui.add_space(8.0);
                        ui.label(format!("“{title}” will be deleted permanently."));
                        ui.add_space(10.0);
                        let (mut done, mut cancel) = (false, false);
                        ui.horizontal(|ui| {
                            done = ui
                                .add(egui::Button::new(RichText::new("Delete").color(ui::DANGER)))
                                .clicked();
                            cancel = ui.button("Cancel").clicked();
                        });
                        if done {
                            confirm = Some(Dialog::Delete { uuid, title });
                        } else if !cancel {
                            keep = Some(Dialog::Delete { uuid, title });
                        }
                    }
                    d @ (Dialog::JamStart { .. } | Dialog::JamJoin { .. } | Dialog::JamName { .. } | Dialog::JamKick { .. }) => {
                        (keep, jam_done) = self.jam_dialog(ui, d);
                    }
                }
            });
        if modal.should_close() {
            keep = None;
        }
        self.dialog = keep;
        if let Some(done) = jam_done {
            self.jam_done(done);
        }
        match confirm {
            Some(Dialog::Edit { uuid, title, description, cover, remove, .. }) => {
                let title = title.trim().to_string();
                let description = description.trim().to_string();
                for pl in &mut self.playlists {
                    if pl.uuid == uuid {
                        pl.title.clone_from(&title);
                        pl.description = Some(description.clone());
                    }
                }
                if let Some(open) = &mut self.open_playlist {
                    if open.uuid == uuid {
                        open.title.clone_from(&title);
                        open.description.clone_from(&description);
                    }
                }
                // TIDAL needs a few seconds to process a new cover: show the
                // chosen image right away, until the real one replaces it
                if let (Some(_), Some(tex)) = (&cover, self.cover_preview.take()) {
                    let key = format!(
                        "https://local-cover.invalid/{uuid}/{}",
                        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis())
                    );
                    self.insert_texture(&key, tex);
                    for pl in &mut self.playlists {
                        if pl.uuid == uuid {
                            pl.square_image = Some(key.clone());
                            pl.image = Some(key.clone());
                        }
                    }
                    if let Some(open) = &mut self.open_playlist {
                        if open.uuid == uuid {
                            open.cover = Some(key);
                        }
                    }
                    self.toast("Saving… the new cover is processed by TIDAL".into());
                }
                self.cover_preview = None;
                if remove && cover.is_none() {
                    self.toast("Removing the custom cover…".into());
                }
                self.net.send(Cmd::EditPlaylist { uuid, title, description, cover, remove_cover: remove });
            }
            Some(Dialog::Delete { uuid, .. }) => {
                self.playlists.retain(|p| p.uuid != uuid);
                if self.open_playlist.as_ref().is_some_and(|o| o.uuid == uuid) {
                    self.open_playlist = None;
                }
                if self.playing_from.as_deref() == Some(uuid.as_str()) {
                    self.playing_from = None;
                }
                self.net.send(Cmd::DeletePlaylist { uuid });
            }
            Some(Dialog::Create { text }) => {
                self.net.send(Cmd::CreatePlaylist { title: text.trim().to_string() });
            }
            // (the jam's dialogs decide through `jam_done`)
            Some(Dialog::JamStart { .. } | Dialog::JamJoin { .. } | Dialog::JamName { .. } | Dialog::JamKick { .. }) | None => {}
        }
    }

    /// Per-card state for the playing indicator and the right-click menu.
    fn card_state(&self, uuid: &str) -> CardState {
        CardState {
            playing_here: self.playing_from.as_deref() == Some(uuid),
            playing: self.playing,
            own: self.playlists.iter().any(|p| p.uuid == uuid),
            shareable: uuid.starts_with("album:") || uuid.starts_with("artist:"),
            bars: self.viz,
        }
    }

    fn open_playlist_from(&mut self, pl: &Playlist) {
        let cached = crate::cache::read::<Vec<Track>>(&format!("tracks-{}", pl.uuid))
            .or_else(|| self.downloads.collection(collection_kind(&pl.uuid), &pl.uuid).map(|c| c.tracks.clone()));
        let same = self.view == View::Playlists
            && self.open_playlist.as_ref().is_some_and(|o| o.uuid == pl.uuid);
        if !same {
            self.push_history();
            self.list_filter.clear();
            self.list_sort = ListSort::Original;
        }
        self.view = View::Playlists;
        let creator = pl
            .creator
            .as_ref()
            .and_then(|c| c.name.clone())
            .unwrap_or_default();
        self.open_playlist = Some(OpenPlaylist {
            uuid: pl.uuid.clone(),
            title: pl.title.clone(),
            creator,
            description: pl.description.clone().unwrap_or_default(),
            cover: pl.cover_url(),
            tracks: cached.clone().unwrap_or_default(),
            loading: cached.is_none(),
        });
        self.request_collection(&pl.uuid);
    }

    fn open_playlist_view(&mut self, ui: &mut egui::Ui) {
        let Some(open) = self.open_playlist.clone() else {
            return;
        };
        // the songs as shown (filtered, sorted): playing starts there and follows that order
        let rows = list_rows(&open.tracks, &self.list_filter, self.list_sort);
        let shown = || rows.iter().filter_map(|&i| open.tracks.get(i).cloned()).collect::<Vec<Track>>();

        ui.horizontal(|ui| {
            if action_button(ui, icons::ARROW_LEFT, "Back", false).clicked() {
                self.go_back();
            }
        });
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            if open.uuid == LIKED_UUID {
                liked_art(ui, 140.0);
            } else {
                cover(ui, &self.textures, open.cover.as_deref(), 140.0);
            }
            ui.add_space(10.0);
            ui.vertical(|ui| {
                ui.add_space(8.0);
                ui.label(RichText::new(&open.title).size(24.0).strong());
                if !open.creator.is_empty() {
                    ui.label(RichText::new(&open.creator).weak());
                }
                if !open.description.is_empty() {
                    ui.add_space(4.0);
                    ui.set_max_width(ui.available_width().min(620.0));
                    ui.add(egui::Label::new(RichText::new(&open.description).color(TEXT_DIM).size(13.0)).wrap());
                }
                ui.add_space(6.0);
                let count = if rows.len() == open.tracks.len() { format!("{} tracks", open.tracks.len()) } else { format!("{} of {} tracks", rows.len(), open.tracks.len()) };
                ui.label(RichText::new(count).weak().size(12.0));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if !rows.is_empty() && action_button(ui, icons::PLAY, "Play all", true).clicked() {
                        self.play_collection_tracks(shown(), Some(open.uuid.clone()));
                    }
                    self.collection_download_button(ui, &open);
                    if self.card_state(&open.uuid).own && action_button(ui, icons::PENCIL_SIMPLE, "Edit details", false).clicked() {
                        self.cover_preview = None;
                        self.dialog = Some(Dialog::Edit {
                            uuid: open.uuid.clone(),
                            title: open.title.clone(),
                            description: open.description.clone(),
                            cover: None,
                            current: open.cover.clone(),
                            remove: false,
                        });
                    }
                });
            });
        });
        ui.add_space(8.0);
        ui.separator();

        if open.loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Loading tracks…");
            });
            return;
        }
        if open.tracks.is_empty() {
            ui.label(RichText::new("This playlist is empty.").weak());
            return;
        }

        if let Some(url) = &open.cover {
            self.request_cover(url);
        }
        self.list_toolbar(ui);
        if rows.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new(format!("No songs with \u{201c}{}\u{201d} in them.", self.list_filter.trim())).weak());
            return;
        }
        // songs of the user's own playlists can be taken out
        let own = open.uuid != LIKED_UUID && self.card_state(&open.uuid).own;
        let current_id = self.current.as_ref().map(|t| t.id);
        let mut play: Option<usize> = None;
        let mut menu_action: Option<(Track, TrackAction)> = None;
        let mut want = Vec::new();
        for (pos, &i) in rows.iter().enumerate() {
            let Some(track) = open.tracks.get(i) else { continue };
            let is_current = current_id == Some(track.id);
            let ctx = TrackCtx { liked: &self.liked_ids, playlists: &self.playlists, playing: self.playing, bars: self.viz, downloads: &self.downloads, offline: self.offline, remove_at: own.then_some(i) };
            let resp = track_row(ui, &self.textures, pos + 1, track, is_current, &mut want, &ctx, &mut menu_action);
            if resp.clicked() {
                play = Some(pos);
            }
        }
        self.request_all(want);
        if let Some((track, action)) = menu_action {
            self.apply_track_action(track, action);
        } else if let Some(pos) = play {
            let source = Some(open.uuid.clone());
            self.play_tracks(shown(), pos, source);
        }
    }

    /// Above the songs of a playlist or album: a field that keeps only the songs with its words,
    /// and the order they are shown in.
    fn list_toolbar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let hint = format!("{}  Filter songs", icons::MAGNIFYING_GLASS);
            ui::glass_input(ui, egui::Id::new("list_filter"), &mut self.list_filter, &hint, 280.0, 1, 14.0);
            if !self.list_filter.is_empty() {
                let clear = ui.add(egui::Button::new(RichText::new(icons::X).size(15.0).color(TEXT_DIM)).frame(false));
                pointer_on_hover(&clear);
                if clear.on_hover_text("Show all songs").clicked() {
                    self.list_filter.clear();
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = match self.list_sort {
                    ListSort::Original => "Sort".to_string(),
                    sort => format!("Sort: {}", ListSort::ALL.iter().find(|(s, _)| *s == sort).map_or("", |(_, l)| *l)),
                };
                let button = action_button(ui, icons::SORT_ASCENDING, &label, false);
                let popup = ui.make_persistent_id("list_sort_menu");
                if button.clicked() {
                    ui.memory_mut(|m| m.toggle_popup(popup));
                }
                egui::popup_below_widget(ui, popup, &button, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                    ui.set_min_width(170.0);
                    for (sort, name) in ListSort::ALL {
                        if ui.selectable_label(self.list_sort == sort, name).clicked() {
                            self.list_sort = sort;
                        }
                    }
                });
            });
        });
        ui.add_space(6.0);
    }

    /// Download a whole album or playlist, show how far that is, or let it go.
    fn collection_download_button(&mut self, ui: &mut egui::Ui, open: &OpenPlaylist) {
        if !self.downloads.signed_in() || open.uuid.starts_with("artist:") {
            return;
        }
        let kind = collection_kind(&open.uuid);
        match self.downloads.progress(kind, &open.uuid) {
            Some((saved, total)) => {
                let (icon, label) = if saved >= total { (icons::CHECK_CIRCLE, "Downloaded".to_string()) } else { (icons::DOWNLOAD_SIMPLE, format!("Downloading {saved}/{total}")) };
                if action_button(ui, icon, &label, false).on_hover_text("Click to remove the download").clicked() {
                    self.downloads.forget(kind, &open.uuid);
                    self.toast("Download removed".into());
                }
                if saved < total {
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                }
            }
            None => {
                if !open.loading && !open.tracks.is_empty() && action_button(ui, icons::DOWNLOAD_SIMPLE, "Download", false).clicked() {
                    self.downloads.keep(crate::download::store::Collection {
                        kind: kind.into(),
                        id: open.uuid.clone(),
                        title: open.title.clone(),
                        cover: open.cover.clone(),
                        tracks: open.tracks.clone(),
                    });
                    self.toast(format!("Downloading “{}”", open.title));
                }
            }
        }
    }

    // ----------------------------------------------------------- view: rewind

    /// It is December and this year's Rewind has not been opened yet.
    fn rewind_waiting(&self) -> bool {
        let (year, month) = today();
        month == 12 && self.user.is_some() && self.cfg.rewind_seen != year
    }

    fn open_rewind(&mut self, year: Option<i32>) {
        if self.view != View::Rewind {
            self.push_history();
        }
        let (now, month) = today();
        if month == 12 && self.cfg.rewind_seen != now {
            self.cfg.rewind_seen = now;
            self.touch();
        }
        self.view = View::Rewind;
        self.open_playlist = None;
        let wanted = year.unwrap_or_else(|| today().0);
        if self.rewind.as_ref().is_none_or(|r| r.year != wanted) {
            // what was loaded before shows at once, also offline
            if let Some(cached) = crate::cache::read::<crate::model::Rewind>(&format!("rewind-{wanted}")) {
                self.rewind = Some(cached);
                self.rewind_month = None;
                self.rewind_since = Instant::now();
            }
        }
        self.rewind_loading = true;
        self.net.send(Cmd::LoadRewind { year });
    }

    fn rewind_view(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if action_button(ui, icons::ARROW_LEFT, "Back", false).clicked() {
                self.go_back();
            }
        });
        ui.add_space(6.0);
        let Some(rewind) = self.rewind.clone() else {
            ui.horizontal(|ui| {
                if self.rewind_loading {
                    ui.spinner();
                    ui.label("Loading your listening activity…");
                } else {
                    ui.label(RichText::new("No listening activity yet.").color(TEXT_DIM));
                }
            });
            return;
        };
        let mut pick_year = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Your {} in music", rewind.year)).size(26.0).strong());
            if self.rewind_loading {
                ui.spinner();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for y in rewind.years.iter().rev() {
                    let label = y.to_string();
                    if pill(ui, &label, *y == rewind.year, 58.0).clicked() && *y != rewind.year {
                        pick_year = Some(*y);
                    }
                }
            });
        });
        if let Some(y) = pick_year {
            self.open_rewind(Some(y));
            return;
        }
        ui.add_space(14.0);

        // the parts come in one after the other
        let age = self.rewind_since.elapsed().as_secs_f32();
        let appear = |i: f32| ((age - i * 0.25) / 0.45).clamp(0.0, 1.0);
        if age < 3.5 {
            ui.ctx().request_repaint();
        }
        let top = rewind.top_artists();
        let total = rewind.streams();
        let mut open_artist: Option<Artist> = None;
        let mut want = Vec::new();

        // 1. how much
        ui.scope(|ui| {
            ui.multiply_opacity(appear(0.0));
            let shown = (total as f64 * f64::from(1.0 - (1.0 - (age / 1.4).min(1.0)).powi(3))).round() as u64;
            ui.label(RichText::new(group_thousands(shown)).size(64.0).strong().color(accent()));
            ui.label(RichText::new(format!("streams in {}", rewind.year)).size(16.0).color(TEXT_DIM));
        });
        ui.add_space(20.0);

        // 2. the artist of the year
        if let Some((artist, n)) = top.first() {
            ui.scope(|ui| {
                ui.multiply_opacity(appear(1.0));
                ui.horizontal(|ui| {
                    let url = artist.picture_url(320);
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(150.0, 150.0), egui::Sense::click());
                    paint_cover_r(ui, &self.textures, url.as_deref(), rect, 75.0);
                    pointer_on_hover(&resp);
                    if resp.clicked() {
                        open_artist = Some(artist.clone());
                    }
                    if let Some(u) = url {
                        want.push(u);
                    }
                    ui.add_space(18.0);
                    ui.vertical(|ui| {
                        ui.add_space(34.0);
                        ui.label(RichText::new("Your top artist").size(13.0).color(TEXT_DIM));
                        ui.label(RichText::new(&artist.name).size(30.0).strong());
                        ui.label(RichText::new(format!("{} streams", group_thousands(*n))).size(14.0).color(accent()));
                    });
                });
            });
            ui.add_space(20.0);
        }

        // 3. the next ones
        if top.len() > 1 {
            ui.scope(|ui| {
                ui.multiply_opacity(appear(2.0));
                section_title(ui, "Top artists");
                for (i, (artist, n)) in top.iter().take(5).enumerate() {
                    if let Some(a) = rewind_artist_row(ui, &self.textures, i + 1, artist, *n, &mut want) {
                        open_artist = Some(a);
                    }
                }
            });
            ui.add_space(20.0);
        }

        // 4. TIDAL's playlists of the year's and the months' most played songs
        let mut act: Option<(Playlist, PlAction)> = None;
        if !rewind.playlists.is_empty() {
            ui.scope(|ui| {
                ui.multiply_opacity(appear(3.0));
                section_title(ui, "Your most played songs");
                ui.horizontal_wrapped(|ui| {
                    for pl in &rewind.playlists {
                        let url = pl.cover_url();
                        let sub = pl.description.clone().unwrap_or_default();
                        let st = self.card_state(&pl.uuid);
                        if let Some(a) = media_card(ui, &self.textures, url.as_deref(), false, false, &pl.title, &sub, &st) {
                            act = Some((pl.clone(), a));
                        }
                        want.extend(url);
                    }
                });
            });
            ui.add_space(20.0);
        }

        // 5. the months
        ui.scope(|ui| {
            ui.multiply_opacity(appear(4.0));
            section_title(ui, "Month by month");
            if let Some(m) = month_bars(ui, &rewind, self.rewind_month, appear(4.0)) {
                self.rewind_month = if self.rewind_month == Some(m) { None } else { Some(m) };
            }
            if let Some(month) = self.rewind_month.and_then(|m| rewind.months.iter().find(|x| x.month == m)) {
                ui.add_space(10.0);
                ui.label(RichText::new(format!("{} · {} streams", month.title, group_thousands(month.streams))).size(15.0).strong());
                for (i, (artist, n)) in month.artists.iter().take(10).enumerate() {
                    if let Some(a) = rewind_artist_row(ui, &self.textures, i + 1, artist, *n, &mut want) {
                        open_artist = Some(a);
                    }
                }
            }
        });
        ui.add_space(16.0);
        ui.label(
            RichText::new("Counted by TIDAL (My Activity). TIDAL does not give apps your genres or minutes, so they are not shown here.")
                .size(12.0)
                .color(TEXT_DIM),
        );
        self.request_all(want);
        if let Some(artist) = open_artist {
            self.open_artist(artist.id, Some(artist));
        }
        if let Some((pl, action)) = act {
            self.apply_pl_action(pl, action);
        }
    }

    // ----------------------------------------------------------- view: import

    fn import_view(&mut self, ui: &mut egui::Ui) {
        let Some(mut st) = self.import.take() else { return };
        if action_button(ui, icons::ARROW_LEFT, "Back", false).clicked() {
            self.go_back();
            return;
        }
        ui.add_space(10.0);
        if !st.loaded {
            self.import = Some(st);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Reading Spotify playlist…").color(TEXT_DIM));
            });
            return;
        }

        let total = st.items.len();
        let done = st.items.iter().filter(|i| i.checked).count();
        let found = st.items.iter().filter(|i| i.found.is_some()).count();
        let unsure = st.items.iter().filter(|i| i.found.is_some() && !i.sure).count();
        let missing = done - st.items.iter().filter(|i| i.checked && i.found.is_some()).count();
        let selected = st.items.iter().filter(|i| i.selected).count();

        let mut want = Vec::new();
        if let Some(url) = &st.cover {
            self.request_cover(url);
        }
        let mut create = false;
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(130.0, 130.0), egui::Sense::hover());
            paint_cover_r(ui, &self.textures, st.cover.as_deref(), rect, 10.0);
            ui.add_space(14.0);
            ui.vertical(|ui| {
                ui.add_space(4.0);
                ui.label(RichText::new("IMPORT SPOTIFY PLAYLIST").size(11.5).strong().color(accent()));
                ui.add_space(2.0);
                ui::glass_input(ui, egui::Id::new("import_title"), &mut st.title, "", 380.0, 1, 21.0);
                ui.add_space(4.0);
                if done < total {
                    ui.add(
                        egui::ProgressBar::new(done as f32 / total.max(1) as f32)
                            .desired_width(380.0)
                            .fill(accent()),
                    );
                    ui.label(
                        RichText::new(format!("{done} / {total} tracks matched"))
                            .size(12.5)
                            .color(TEXT_DIM),
                    );
                } else {
                    ui.label(
                        RichText::new(format!(
                            "{found} of {total} matched · {unsure} unsure · {missing} not found"
                        ))
                        .color(TEXT_DIM),
                    );
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let ready = done == total && selected > 0 && !st.title.trim().is_empty();
                    ui.add_enabled_ui(ready, |ui| {
                        if action_button(ui, icons::PLUS, &format!("Create as TIDAL playlist ({selected})"), true)
                            .clicked()
                        {
                            create = true;
                        }
                    });
                    if unsure > 0
                        && action_button(ui, icons::X, "Deselect uncertain", false).clicked()
                    {
                        for item in st.items.iter_mut().filter(|i| !i.sure) {
                            item.selected = false;
                        }
                    }
                });
            });
        });
        if total >= 100 {
            ui.add_space(6.0);
            ui.label(
                RichText::new("Spotify returns at most 100 tracks – the playlist may be longer.")
                    .size(12.5)
                    .color(ui::WARN),
            );
        }
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);

        for item in &mut st.items {
            if import_row(ui, &self.textures, item, &mut want) {
                item.selected = !item.selected;
            }
        }
        self.request_all(want);

        if create {
            let track_ids = st
                .items
                .iter()
                .filter(|i| i.selected)
                .filter_map(|i| i.found.as_ref().map(|t| t.id))
                .collect();
            self.net.send(Cmd::ImportCreate { title: st.title.trim().to_string(), track_ids });
            self.toast("Creating playlist…".into());
            self.go_home();
            return;
        }
        self.import = Some(st);
    }

    // ------------------------------------------------------------ view: artist

    fn artist_view(&mut self, ui: &mut egui::Ui) {
        let Some(page) = self.current_artist.and_then(|id| self.artist_pages.get(&id)).cloned() else {
            return;
        };
        let artist = &page.artist;

        if action_button(ui, icons::ARROW_LEFT, "Back", false).clicked() {
            self.go_back();
        }
        ui.add_space(10.0);

        // header
        let pic = artist.picture_url(320);
        if let Some(url) = &pic {
            self.request_cover(url);
        }
        let mut play_top = false;
        let mut share = false;
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(150.0, 150.0), egui::Sense::hover());
            paint_cover_r(ui, &self.textures, pic.as_deref(), rect, 75.0);
            ui.add_space(14.0);
            ui.vertical(|ui| {
                ui.add_space(26.0);
                ui.label(RichText::new("ARTIST").size(11.5).strong().color(accent()));
                ui.label(RichText::new(&artist.name).size(34.0).strong());
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if !page.top_tracks.is_empty()
                        && action_button(ui, icons::PLAY, "Play", true).clicked()
                    {
                        play_top = true;
                    }
                    if action_button(ui, icons::SHARE_NETWORK, "Share", false).clicked() {
                        share = true;
                    }
                });
            });
        });
        ui.add_space(10.0);

        if page.top_tracks.is_empty() && !page.done {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Loading…").color(TEXT_DIM));
            });
        }

        let mut want = Vec::new();
        let mut play: Option<usize> = None;
        let mut menu_action: Option<(Track, TrackAction)> = None;
        let mut act: Option<(Playlist, PlAction)> = None;
        let current_id = self.current.as_ref().map(|t| t.id);

        if !page.top_tracks.is_empty() {
            section_title(ui, "Popular tracks");
            let limit = if self.artist_all_tracks { page.top_tracks.len() } else { 5 };
            for (i, track) in page.top_tracks.iter().take(limit).enumerate() {
                let ctx = TrackCtx { liked: &self.liked_ids, playlists: &self.playlists, playing: self.playing, bars: self.viz, downloads: &self.downloads, offline: self.offline, remove_at: None };
                let resp = track_row(
                    ui,
                    &self.textures,
                    i + 1,
                    track,
                    current_id == Some(track.id),
                    &mut want,
                    &ctx,
                    &mut menu_action,
                );
                if resp.clicked() {
                    play = Some(i);
                }
            }
            if page.top_tracks.len() > 5 {
                ui.add_space(4.0);
                let (icon, label) = if self.artist_all_tracks {
                    (icons::CARET_RIGHT, "Show less")
                } else {
                    (icons::CARET_RIGHT, "Show all")
                };
                if action_button(ui, icon, label, false).clicked() {
                    self.artist_all_tracks = !self.artist_all_tracks;
                }
            }
        }

        for (title, list) in [
            ("Albums", &page.albums),
            ("EPs", &page.eps),
            ("Singles", &page.singles),
            ("Compilations", &page.compilations),
        ] {
            if list.is_empty() {
                continue;
            }
            section_title(ui, title);
            ui.horizontal_wrapped(|ui| {
                for album in list {
                    let url = album.cover_url(320);
                    let sub = match album.year() {
                        Some(year) => format!("{year} · {}", album_kind(album)),
                        None => album_kind(album).to_string(),
                    };
                    let pl = album.as_playlist();
                    let st = self.card_state(&pl.uuid);
                    if let Some(a) = media_card(ui, &self.textures, url.as_deref(), false, false, &album.title, &sub, &st) {
                        act = Some((pl, a));
                    }
                    if let Some(u) = url {
                        want.push(u);
                    }
                }
            });
        }

        if page.done
            && page.top_tracks.is_empty()
            && page.albums.is_empty()
            && page.eps.is_empty()
            && page.singles.is_empty()
            && page.compilations.is_empty()
        {
            ui.label(RichText::new("No releases found.").color(TEXT_DIM));
        }

        self.request_all(want);
        if play_top {
            self.play_collection_tracks(page.top_tracks.clone(), Some(format!("artist:{}", artist.id)));
        }
        if share {
            self.share_url(format!("https://tidal.com/artist/{}", artist.id), ShareTarget::All);
        }
        if let Some((track, action)) = menu_action {
            self.apply_track_action(track, action);
        } else if let Some(index) = play {
            self.play_tracks(page.top_tracks.clone(), index, Some(format!("artist:{}", artist.id)));
        }
        if let Some((pl, action)) = act {
            self.apply_pl_action(pl, action);
        }
    }

    // -------------------------------------------------- full-screen player

    fn now_playing_view(&mut self, ui: &mut egui::Ui) {
        let Some(track) = self.current.clone() else { return };
        let mut close = false;

        // top bar: close on the left, tabs on the right, in the look of the header buttons
        ui.horizontal(|ui| {
            // an icon-only tile in the look of the home and settings buttons
            let (tile, resp) = ui.allocate_exact_size(egui::vec2(38.0, 38.0), egui::Sense::click());
            pointer_on_hover(&resp);
            top_tile(ui, tile, resp.hovered(), false, icons::ARROWS_IN_SIMPLE, 18.0, ui::TEXT, egui::FontFamily::Proportional);
            if resp.on_hover_text("Minimize (Esc)").clicked() {
                close = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let tabs = [("Lyrics", NowTab::Lyrics), ("Credits", NowTab::Credits)];
                let selected = usize::from(self.now_tab != NowTab::Lyrics);
                let labels: Vec<&str> = tabs.iter().map(|(l, _)| *l).collect();
                if let Some(i) = ui::segmented(ui, egui::Id::new("now_tabs"), &labels, selected) {
                    self.now_tab = tabs[i].1;
                }
            });
        });
        ui.add_space(6.0);

        let area = ui.available_rect_before_wrap();
        let left_w = area.width() * 0.5;

        // cover, title and artists
        let size = (left_w - 40.0).min(area.height() - 110.0).clamp(180.0, 620.0);
        let block_h = size + 96.0;
        let top = area.top() + ((area.height() - block_h) * 0.5).max(0.0);
        let cover_rect = egui::Rect::from_min_size(
            egui::pos2(area.left() + (left_w - size) * 0.5, top),
            egui::vec2(size, size),
        );
        let big = track.cover_url(750);
        if let Some(url) = &big {
            self.request_cover(url);
        }
        let url = match &big {
            Some(u) if self.textures.contains_key(u) => Some(u.clone()),
            _ => track.cover_url(COVER_NOW),
        };
        let best = self.animated.texture(track.id).or_else(|| big.as_ref().and_then(|u| self.textures.get(u)).map(eframe::egui::TextureHandle::id));
        let small = track.cover_url(COVER_NOW).and_then(|u| self.textures.get(&u)).map(eframe::egui::TextureHandle::id);
        let age = self.track_changed.elapsed().as_secs_f32();
        let textures = &self.textures;
        self.cover3d.reflection = self.cfg.cover_reflection;
        self.cover3d.holo = self.cfg.cover_holo;
        self.cover3d.show(
            ui,
            cover_rect,
            track.id,
            best,
            small,
            age,
            self.cover_flood_secs,
            self.cfg.cover_effect,
            |ui, rect| {
                paint_cover_r(ui, textures, url.as_deref(), rect, 14.0);
            },
        );

        let text_rect = egui::Rect::from_min_size(
            egui::pos2(cover_rect.left(), cover_rect.bottom() + 16.0),
            egui::vec2(size, 76.0),
        );
        let mut text = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(text_rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        text.spacing_mut().item_spacing.y = 4.0;
        text.add(egui::Label::new(RichText::new(&track.title).size(28.0).strong()).truncate());
        let mut open_artist = artist_links(&mut text, &track.artist_list(), 17.0, TEXT_DIM);

        // right column: lyrics or credits
        let right = egui::Rect::from_min_max(
            egui::pos2(area.left() + left_w + 20.0, area.top()),
            area.max,
        );
        let mut side = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(right)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        let mut seek_to = None;
        match self.now_tab {
            NowTab::Lyrics => seek_to = self.lyrics_panel(&mut side),
            NowTab::Credits => {
                if open_artist.is_none() {
                    open_artist = self.credits_panel(&mut side);
                } else {
                    self.credits_panel(&mut side);
                }
            }
        }
        ui.allocate_rect(area, egui::Sense::hover());

        if let Some(t) = seek_to {
            self.seek(t);
        }
        if close {
            self.now_open = false;
        }
        if let Some(artist) = open_artist {
            self.open_artist(artist.id, Some(artist));
        }
    }

    /// Lyrics with the currently sung line highlighted; returns a clicked line's time.
    fn lyrics_panel(&mut self, ui: &mut egui::Ui) -> Option<f64> {
        let Some(lyrics) = self.lyrics.clone() else {
            ui.add_space(40.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Loading lyrics…").color(TEXT_DIM));
            });
            return None;
        };
        if lyrics.is_empty() {
            ui.add_space(40.0);
            ui.label(RichText::new("No lyrics available for this track.").size(16.0).color(TEXT_DIM));
            return None;
        }

        if lyrics.synced.is_empty() {
            egui::ScrollArea::vertical().id_salt("lyrics_scroll").auto_shrink([false, false]).show(ui, |ui| {
                ui.add_space(ui.available_height() * 0.2);
                for line in lyrics.plain.lines() {
                    ui.add(egui::Label::new(RichText::new(line).size(24.0).color(ui::TEXT)));
                }
                ui.add_space(40.0);
            });
            return None;
        }
        let id = self.current.as_ref().map_or(0, |t| t.id);
        if self.lyrics_view.track != Some(id) {
            self.lyrics_view.set(id, &lyrics.synced, self.duration);
        }
        let time = self.lyric_time();
        self.lyrics_view.depth = self.cfg.lyric_depth;
        self.lyrics_view.show(ui, time, self.playing && !self.finished)
    }

    /// The song's time as the ear has it: the engine's count, run on smoothly, a hair behind.
    fn lyric_time(&self) -> f64 {
        let ahead = if self.playing && !self.finished && self.loading.is_none() && !self.scrubbing {
            self.position_at.elapsed().as_secs_f64().min(0.6)
        } else {
            0.0
        };
        self.position + ahead - 0.06 + f64::from(self.cfg.lyric_offset_ms) / 1000.0
    }

    /// Songwriters, performers and crew; returns a clicked person who has an artist page.
    fn credits_panel(&mut self, ui: &mut egui::Ui) -> Option<Artist> {
        let Some(groups) = self.credits.clone() else {
            ui.add_space(40.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Loading credits…").color(TEXT_DIM));
            });
            return None;
        };
        if groups.is_empty() {
            ui.add_space(40.0);
            ui.label(RichText::new("No credits available for this track.").size(16.0).color(TEXT_DIM));
            return None;
        }
        let mut groups = groups;
        groups.sort_by_key(|g| credit_priority(&g.role));

        let mut clicked = None;
        egui::ScrollArea::vertical()
            .id_salt("credits_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(12.0);
                for group in &groups {
                    ui.label(RichText::new(credit_role(&group.role)).size(12.5).strong().color(accent()));
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        for (i, (name, id)) in group.people.iter().enumerate() {
                            if i > 0 {
                                ui.label(RichText::new(", ").size(18.0).color(TEXT_DIM));
                            }
                            let label = egui::Label::new(RichText::new(name).size(18.0));
                            match id {
                                Some(id) => {
                                    let resp = ui.add(label.sense(egui::Sense::click()));
                                    if resp.hovered() {
                                        resp.ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                                        let y = resp.rect.bottom() - 1.0;
                                        ui.painter().line_segment(
                                            [egui::pos2(resp.rect.left(), y), egui::pos2(resp.rect.right(), y)],
                                            egui::Stroke::new(1.0_f32, ui::TEXT),
                                        );
                                    }
                                    if resp.clicked() {
                                        clicked = Some(Artist { id: *id, name: name.clone(), picture: None });
                                    }
                                }
                                None => {
                                    ui.add(label);
                                }
                            }
                        }
                    });
                    ui.add_space(14.0);
                }
            });
        clicked
    }

    // ------------------------------------------------------------ queue panel

    fn queue_panel(&mut self, ui: &mut egui::Ui) {
        enum Act {
            Jump(usize),
            Remove(usize),
            Clear,
        }
        let mut act: Option<Act> = None;
        let mut close = false;

        let in_jam = self.in_jam();
        let mut tab = None;
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            if in_jam {
                // the jam has a tab of its own next to the queue
                if ui::pill(ui, "Queue", !self.jam_tab, 64.0).clicked() {
                    tab = Some(false);
                }
                if ui::pill(ui, &format!("{}  Jam", icons::USERS_THREE), self.jam_tab, 64.0).clicked() {
                    tab = Some(true);
                }
            } else {
                ui.label(RichText::new("Queue").strong().size(18.0));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::click());
                pointer_on_hover(&resp);
                let color = if resp.hovered() { ui::TEXT } else { TEXT_DIM };
                ui::paint_icon(ui.painter(), rect.center(), icons::X, 17.0, color, egui::FontFamily::Proportional);
                close = resp.clicked();
            });
        });
        ui.add_space(8.0);
        if let Some(t) = tab {
            self.jam_tab = t;
        }
        if in_jam && self.jam_tab {
            self.jam_panel(ui);
            if close {
                self.queue_open = false;
            }
            return;
        }

        let upcoming = self.upcoming();
        let mut want = Vec::new();
        egui::ScrollArea::vertical()
            .id_salt("queue_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if let Some(track) = &self.current {
                    queue_heading(ui, "Now playing", None);
                    queue_row(ui, &self.textures, track, true, self.jam_added_now().as_deref(), &mut want);
                }
                if upcoming.is_empty() {
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.label(RichText::new("No more tracks in the queue.").color(TEXT_DIM));
                    });
                    return;
                }
                if queue_heading(ui, "Next up", Some("Clear")) {
                    act = Some(Act::Clear);
                }
                for &idx in upcoming.iter().take(150) {
                    let Some(track) = self.queue.get(idx) else { continue };
                    match queue_row(ui, &self.textures, track, false, self.jam_added_by(idx).as_deref(), &mut want) {
                        QueueClick::Play => act = Some(Act::Jump(idx)),
                        QueueClick::Remove => act = Some(Act::Remove(idx)),
                        QueueClick::None => {}
                    }
                }
            });
        self.request_all(want);

        if close {
            self.queue_open = false;
        }
        match act {
            Some(Act::Jump(idx)) => self.queue_jump(idx),
            Some(Act::Remove(idx)) => self.queue_remove(idx),
            Some(Act::Clear) => {
                let mut idxs = self.upcoming();
                idxs.sort_unstable_by(|a, b| b.cmp(a));
                for idx in idxs {
                    self.queue_remove(idx);
                }
            }
            None => {}
        }
    }

    fn request_all(&mut self, urls: Vec<String>) {
        for url in urls {
            self.request_cover(&url);
        }
    }

    // ------------------------------------------------------------ view: login

    /// The sign-in screen: the whole window, drifting colour clouds, and a little in the middle.
    fn login_view(&mut self, ui: &mut egui::Ui, area: egui::Rect) {
        use crate::login;
        let ctx = ui.ctx().clone();
        let time = ctx.input(|i| i.time) as f32;
        ui.painter().rect_filled(area, 0.0, ui::BG);
        login::backdrop(&ui.painter().with_clip_rect(area), area, time);
        ctx.request_repaint_after(Duration::from_millis(33));

        let rise = ctx.animate_bool_with_time(egui::Id::new("login-in"), true, 0.7);
        let column = egui::Rect::from_center_size(
            area.center() + egui::vec2(0.0, (1.0 - rise) * 16.0 - 10.0),
            egui::vec2(360.0_f32.min(area.width() - 32.0), 330.0),
        );
        let mut inner = ui.new_child(
            egui::UiBuilder::new().max_rect(column).layout(egui::Layout::top_down(egui::Align::Center)),
        );
        let ui = &mut inner;
        ui.set_opacity(rise);
        if let Some(logo) = login::logo(&ctx) {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(84.0, 84.0), egui::Sense::hover());
            ui.painter().image(
                logo.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        ui.add_space(14.0);
        login::title(ui, "Oxytide", 38.0);
        ui.add_space(4.0);
        login::title(ui, "A fast, native TIDAL client", 15.5);
        ui.add_space(34.0);

        if let Some(code) = &self.device_code {
            login::code_tiles(ui, &code.user_code);
            ui.add_space(22.0);
            let url = code.uri_complete.clone().unwrap_or_else(|| code.uri.clone());
            ui.horizontal(|ui| {
                let w = 230.0 + 12.0 + 76.0;
                ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                if login::primary_button(ui, "Open in browser", true).clicked() {
                    open_url(&url);
                }
                ui.add_space(4.0);
                if login::secondary_button(ui, "Copy").clicked() {
                    ui.ctx().copy_text(code.user_code.clone());
                    self.toast = Some(("Code copied".to_string(), Instant::now()));
                }
            });
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                let w = 200.0;
                ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                ui.spinner();
                ui.label(login::hint("Waiting for you to confirm…"));
            });
        } else {
            if login::primary_button(ui, "Sign in with TIDAL", !self.login_busy).clicked() {
                self.login_busy = true;
                self.net.send(Cmd::Login);
            }
            ui.add_space(18.0);
            if self.login_busy {
                ui.horizontal(|ui| {
                    let w = 170.0;
                    ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                    ui.spinner();
                    ui.label(login::hint("Preparing connection…"));
                });
            }
        }
    }

    // ------------------------------------------------------------------ shell

    /// The small notification at the bottom: a quiet glass pill with a small icon and the text.
    /// It slides up a little as it fades in and fades out again.
    /// A small note at the top while there is no connection.
    fn offline_pill(&self, ctx: &egui::Context) {
        if !self.offline {
            return;
        }
        egui::Area::new(egui::Id::new("offline_pill"))
            // in the top bar, left of the settings button
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-(ui::GAP + 58.0), 21.0))
            .interactable(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let text = "Offline · downloads play";
                let galley = ui.painter().layout_no_wrap(text.into(), egui::FontId::proportional(12.5), TEXT_DIM);
                let size = egui::vec2(galley.size().x + 44.0, 26.0);
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                let p = ui.painter();
                let round = ui::corners(size.y);
                p.rect_filled(rect, round, ui::with_alpha(ui::panel_solid(), 220));
                p.rect_stroke(rect, round, egui::Stroke::new(1.0_f32, ui::EDGE), egui::StrokeKind::Inside);
                ui::paint_icon(p, egui::pos2(rect.left() + 17.0, rect.center().y), icons::WIFI_SLASH, 14.0, TEXT_DIM, egui::FontFamily::Proportional);
                p.galley(egui::pos2(rect.left() + 32.0, rect.center().y - galley.size().y / 2.0), galley, TEXT_DIM);
            });
    }

    fn status_toast(&mut self, ctx: &egui::Context) {
        const LIFE: f32 = 3.6;
        let Some((message, at)) = &self.toast else {
            return;
        };
        let age = at.elapsed().as_secs_f32();
        if age > LIFE {
            self.toast = None;
            return;
        }
        let smooth = |x: f32| {
            let t = x.clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let appear = smooth(age / 0.25);
        let alpha = appear * (1.0 - smooth((age - (LIFE - 0.4)) / 0.4));
        let (icon, tone) = toast_kind(message);
        let fade = |c: Color32, a: f32| ui::with_alpha(c, (a * alpha).clamp(0.0, 255.0) as u8);
        egui::Area::new(egui::Id::new("toast"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -(PLAYER_HEIGHT + ui::GAP * 3.0) + (1.0 - appear) * 10.0))
            .interactable(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let galley = ui.painter().layout(
                    message.clone(),
                    egui::FontId::proportional(13.5),
                    fade(ui::TEXT, 255.0),
                    (ctx.screen_rect().width() - 140.0).clamp(160.0, 440.0),
                );
                let size = egui::vec2(galley.size().x + 58.0, galley.size().y.max(18.0) + 20.0);
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                let p = ui.painter();
                let round = egui::CornerRadius::same(14);
                p.rect_filled(rect, round, fade(ui::panel_solid(), 240.0));
                p.rect_stroke(rect, round, egui::Stroke::new(1.0_f32, fade(ui::TEXT, 26.0)), egui::StrokeKind::Inside);
                ui::paint_icon(p, egui::pos2(rect.left() + 22.0, rect.center().y), icon, 16.0, fade(tone, 255.0), egui::FontFamily::Proportional);
                p.galley(egui::pos2(rect.left() + 40.0, rect.center().y - galley.size().y / 2.0), galley, fade(ui::TEXT, 255.0));
            });
        ctx.request_repaint();
    }
}

/// Icon and colour of a notification, judged by what it says.
fn toast_kind(message: &str) -> (&'static str, Color32) {
    let m = message.to_lowercase();
    if ["can't", "cannot", "could not", "couldn't", "failed", "error", "please sign in", "not available", "unable"]
        .iter()
        .any(|w| m.contains(w))
    {
        (icons::WARNING_CIRCLE, ui::DANGER)
    } else if m.ends_with('…') || m.ends_with("...") || m.starts_with("saving") || m.starts_with("removing") {
        (icons::INFO, accent())
    } else {
        (icons::CHECK_CIRCLE, accent())
    }
}

/// Consume both edges before egui derives pointer/drag state from the events.
fn navigation_input(input: &mut egui::RawInput, mut navigate: impl FnMut(egui::PointerButton)) {
    input.events.retain(|event| {
        if let egui::Event::PointerButton {
            button: button @ (egui::PointerButton::Extra1 | egui::PointerButton::Extra2),
            pressed,
            ..
        } = event
        {
            if *pressed {
                navigate(*button);
            }
            false
        } else {
            true
        }
    });
}

/// The window of the app: lends the app to eframe for as long as the window is open.
pub struct Window<'a> {
    app: &'a mut App,
}

impl<'a> Window<'a> {
    pub fn new(app: &'a mut App) -> Self {
        Self { app }
    }
}

impl eframe::App for Window<'_> {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.app.raw_input_hook(ctx, input);
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        #[cfg(target_os = "linux")]
        self.app.egl.note();
        self.app.on_exit(gl);
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.app.update(ctx, frame);
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        #[cfg(debug_assertions)]
        shot_clicks(input);
        navigation_input(input, |button| {
            if self.user.is_some() {
                match button {
                    egui::PointerButton::Extra1 => self.go_back(),
                    egui::PointerButton::Extra2 => self.go_forward(),
                    _ => {}
                }
            }
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.detach();
        // Quit from the app menu, Cmd+Q and logging out end the process on macOS right after
        // this; `finish` in `main` is never reached.
        #[cfg(target_os = "macos")]
        if self.quitting {
            self.finish();
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // no vsync there (see `main`): do not draw faster than a screen can show
        if on_wayland() {
            std::thread::sleep(FRAME_GAP.saturating_sub(self.frame_at.elapsed()));
        }
        self.frame_at = Instant::now();
        self.textures.next_frame();
        self.blur_tex.next_frame();
        #[cfg(debug_assertions)]
        self.debug_shot(ctx);
        self.sync_budget = 24;
        // Ctrl + Plus / Minus / 0 change the size too: keep it for the next start
        let zoom = crate::config::ui_scale(ctx.zoom_factor());
        if (zoom - ctx.zoom_factor()).abs() > 0.001 {
            ctx.set_zoom_factor(zoom);
        }
        if (zoom - self.cfg.ui_scale).abs() > 0.001 {
            self.cfg.ui_scale = zoom;
            self.touch();
        }
        self.window_events(ctx);
        self.tick();
        self.prepare_hovered(ctx);
        self.prefetch_covers();
        let full = self.now_open && self.current.is_some() && self.user.is_some();
        if full && ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !ctx.wants_keyboard_input() {
            self.now_open = false;
        }
        if full {
            let id = self.current.as_ref().map(|t| t.id);
            if self.info_for != id {
                self.info_for = id;
                self.lyrics = None;
                self.credits = None;
                self.lyrics_view.clear();
                if let Some(track_id) = id {
                    self.net.send(Cmd::LoadTrackInfo { track_id });
                }
            }
        }
        self.viz = if self.playing {
            viz_bars(&self.eq_shared.spectrum(), &mut self.viz_ref, ctx.input(|i| i.stable_dt))
        } else {
            [0.0; VIZ_BARS]
        };
        #[cfg(debug_assertions)]
        if self.shot.play {
            self.viz = [0.9, 0.55, 0.75, 0.4, 0.6];
        }
        self.shortcuts(ctx);

        // the Winamp look replaces everything below while it is on
        if self.user.is_some() && self.cfg.winamp.enabled && self.winamp.is_none() {
            self.enter_winamp(ctx);
        }
        if self.winamp.is_some() {
            if self.user.is_some() {
                self.winamp_frame(ctx);
                return;
            }
            // signed out: the sign-in needs Oxytide's look; it comes back after signing in
            self.leave_winamp(ctx, true);
        }
        self.restore_size(ctx);

        // wallpaper: blurred cover + the palette of the current song
        let cover_url = self.current.as_ref().and_then(|t| t.cover_url(COVER_NOW));
        let mut palette = cover_url.as_ref().and_then(|u| self.palettes.get(u)).copied();
        if palette.is_some() {
            self.last_palette = palette;
        } else if cover_url.is_some() {
            // the cover is still on its way: keep the colours of the song before
            palette = self.last_palette;
        } else {
            self.last_palette = None;
        }
        // a theme file sets the colours itself (and with `follow_cover` still follows the cover)
        let custom = self.custom_theme().cloned();
        let follow = custom.as_ref().is_none_or(|c| c.follow_cover);
        let (target, target_theme) = match &custom {
            Some(c) => {
                let cover = if c.follow_cover { palette } else { None };
                let theme = match cover {
                    Some(p) => {
                        let t = ui::theme_for(p);
                        // a grey cover has nothing to follow: the theme's own colours stay
                        if t.accent == ui::DEFAULT_ACCENT { ui::Theme { light: t.light, ..c.theme() } } else { t }
                    }
                    None => c.theme(),
                };
                (cover.unwrap_or(c.wallpaper), theme)
            }
            None => (
                if self.cfg.cover_backdrop { palette.unwrap_or(ui::DEFAULT_PALETTE) } else { ui::DEFAULT_PALETTE },
                match palette {
                    Some(p) if self.cfg.theme_from_cover => ui::theme_for(p),
                    _ => ui::Theme::default(),
                },
            ),
        };
        // a theme with fixed colours has no blurred cover behind it
        let use_cover_backdrop = self.cfg.cover_backdrop && follow;
        let dt = ctx.input(|i| i.stable_dt).min(0.1);
        // The colours glide to the next song's over as long as its cover transition (the
        // crossfade, if there is one) and start with the song, not when the cover arrives.
        let now = ctx.input(|i| i.time);
        let age = self.track_changed.elapsed().as_secs_f32();
        let (secs, head) = if age < 2.5 { (self.cover_flood_secs.clamp(1.4, 10.0), age) } else { (1.0, 0.0) };
        let lerp3 = |a: [Color32; 3], b: [Color32; 3], t: f32| [ui::lerp_color(a[0], b[0], t), ui::lerp_color(a[1], b[1], t), ui::lerp_color(a[2], b[2], t)];
        self.bg_colors = self.bg_glide.at(now, target, secs, head, lerp3);
        ui::set_wall_colors(&self.bg_colors);
        let theme = self.theme_glide.at(now, target_theme, secs, head, ui::lerp_theme);
        let moving = !self.bg_glide.done(now) || !self.theme_glide.done(now);
        if theme != self.theme {
            self.theme = theme;
            ui::set_theme(self.theme);
            ui::apply_visuals(ctx);
        }
        if moving {
            ctx.request_repaint();
        }
        self.ensure_wallpaper();
        // animated cover: its pictures also move the backdrop a little
        let video = self
            .current
            .as_ref()
            .filter(|_| self.cfg.animated_covers && !self.window_hidden && self.user.is_some())
            .and_then(|t| self.video_source(t));
        let thumb = self.animated.update(
            ctx,
            self.current.as_ref().map(|t| t.id),
            video,
            self.playing && !self.finished,
            self.cover_flood_secs + 1.5,
            use_cover_backdrop,
        );
        if let (Some(thumb), Some(url)) = (thumb, self.wallpaper_url()) {
            if let Some(tex) = self.blur_tex.get_mut(&url) {
                tex.set(thumb, egui::TextureOptions::LINEAR);
            }
        }
        // cross-fade the backdrop when the song (cover) changes
        let ready = cover_url.clone().filter(|u| self.blur_tex.contains_key(u));
        if ready.is_some() && ready != self.wall_url {
            self.wall_prev = self.wall_url.take();
            self.wall_url = ready;
            self.wall_t = 0.0;
        }
        if self.wall_t < 1.0 {
            self.wall_t = (self.wall_t + dt / self.bg_glide.secs().max(0.8)).min(1.0);
            ctx.request_repaint();
        }
        let tex = |u: &Option<String>| u.as_ref().and_then(|u| self.blur_tex.get(u)).map(eframe::egui::TextureHandle::id);
        let backdrop = use_cover_backdrop;
        ui::paint_song_wallpaper(
            ctx,
            &self.bg_colors,
            if backdrop { tex(&self.wall_url) } else { None },
            if backdrop { tex(&self.wall_prev) } else { None },
            self.wall_t,
            ui::WallFx { fluid: self.cfg.fluid_backdrop, time: now as f32 },
        );
        if self.cfg.fluid_backdrop {
            ctx.request_repaint_after(Duration::from_millis(33));
        }

        // Layout: floating glass cards on the wallpaper, all with the same gap
        // to each other and to the window edge. Every card clips its content.
        let full = self.now_open && self.current.is_some() && self.user.is_some();
        if !full {
            // closed: the next time it opens, no flood for a song that changed meanwhile
            self.cover3d.reset();
        }
        let logged_in = self.user.is_some();
        let show_player = logged_in || self.current.is_some();
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let g = ui::GAP;
                let screen = ui.max_rect();
                if !logged_in {
                    self.login_view(ui, screen);
                    return;
                }
                let header = egui::Rect::from_min_max(
                    screen.min + egui::vec2(g, g),
                    egui::pos2(screen.right() - g, screen.top() + g + HEADER_HEIGHT),
                );
                let player = egui::Rect::from_min_max(
                    egui::pos2(screen.left() + g, screen.bottom() - g - PLAYER_HEIGHT),
                    screen.max - egui::vec2(g, g),
                );
                let bottom = if show_player { player.top() - g } else { screen.bottom() - g };
                let mut body = egui::Rect::from_min_max(
                    egui::pos2(screen.left() + g, header.bottom() + g),
                    egui::pos2(screen.right() - g, bottom),
                );

                section(ui, "header", header, None, egui::Vec2::ZERO, |ui| self.header(ui, full));
                if show_player {
                    section(ui, "player", player, Some(ui::panel()), egui::vec2(18.0, 10.0), |ui| {
                        self.player_bar(ui);
                    });
                }
                if logged_in && !full {
                    let t = ui.ctx().animate_bool_with_time_and_easing(
                        egui::Id::new("library_open"),
                        self.cfg.sidebar_expanded,
                        0.24,
                        egui::emath::easing::cubic_in_out,
                    );
                    self.sidebar_t = t;
                    let width = LIBRARY_COLLAPSED + (LIBRARY_EXPANDED - LIBRARY_COLLAPSED) * t;
                    let side = egui::Rect::from_min_size(body.min, egui::vec2(width, body.height()));
                    section(ui, "library", side, Some(ui::panel()), egui::vec2(8.0, 12.0), |ui| self.library(ui));
                    body.min.x = side.right() + g;
                }
                if logged_in && self.queue_open && !full {
                    let queue = egui::Rect::from_min_max(egui::pos2(body.right() - QUEUE_WIDTH, body.top()), body.max);
                    section(ui, "queue", queue, Some(ui::panel()), egui::vec2(10.0, 12.0), |ui| self.queue_panel(ui));
                    body.max.x = queue.left() - g;
                }
                let fill = if full { ui::panel_clear() } else { ui::panel() };
                // little side padding here: the scrollbar sits near the card edge,
                // the content gets its own margin inside the scroll area
                section(ui, "main", body, Some(fill), egui::vec2(8.0, 18.0), |ui| {
                    let pad = egui::Margin::symmetric(18, 0);
                    if full {
                        egui::Frame::new().inner_margin(pad).show(ui, |ui| self.now_playing_view(ui));
                        return;
                    }
                    egui::ScrollArea::vertical()
                        .id_salt(("main_scroll", self.view as u8))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            egui::Frame::new().inner_margin(pad).show(ui, |ui| match self.view {
                                View::Search => self.search_view(ui),
                                View::Playlists => self.playlists_view(ui),
                                View::Artist => self.artist_view(ui),
                                View::Import => self.import_view(ui),
                                View::Rewind => self.rewind_view(ui),
                            });
                            ui.add_space(8.0);
                        });
                });
            });

        self.auto_search(ctx);
        self.dialog_ui(ctx);
        self.profile_menu(ctx);
        self.settings_modal(ctx);
        self.status_toast(ctx);
        self.offline_pill(ctx);

        let interval = if self.playing && self.settings_open && self.settings_tab == SettingsTab::Equalizer {
            33
        } else if self.playing && self.now_open {
            16
        } else if self.playing || self.login_busy || self.playlists_loading {
            150
        } else {
            500
        };
        ctx.request_repaint_after(Duration::from_millis(interval));
    }
}

// ------------------------------------------------------------- free helpers

/// Cover textures kept at most (bytes on the GPU); what is on screen stays regardless.
const TEXTURE_BYTES: usize = 96 * 1024 * 1024;
/// How long the pointer rests on a song before it is made ready to play.
const HOVER_PREPARE: Duration = Duration::from_millis(150);
/// A prepared stream address is kept a minute; prepare a song again after that.
const PREPARED_AGAIN: Duration = Duration::from_secs(50);
const HOVERED_TRACK: &str = "oxytide-hovered-track";
/// Covers on disk are decoded in the frame (no pop-in) only while the frame has not taken this long;
/// the rest come from the network worker's threads.
const SYNC_DECODE_TIME: Duration = Duration::from_millis(6);
/// Blurred backdrops kept: the current one, the one fading out and a few for going back.
const BACKDROPS: usize = 4;
/// Small things kept per album, artist or cover (Discord details, pictures, palettes).
const METADATA_ENTRIES: usize = 2048;
/// Artist pages kept for going back.
const ARTIST_PAGES: usize = 32;

/// The cover textures, by picture: a mix cover whose address only got a new token is the same
/// texture (see `net::picture_key`).
struct Textures(crate::lru::Lru<String, TextureHandle>);

impl Textures {
    fn new(budget: usize) -> Self {
        Self(crate::lru::Lru::new(budget))
    }

    fn get(&self, url: &str) -> Option<&TextureHandle> {
        self.0.get(crate::net::picture_key(url))
    }

    fn contains_key(&self, url: &str) -> bool {
        self.0.contains_key(crate::net::picture_key(url))
    }

    /// Keep a texture; returns the (keys of the) ones that had to make room.
    fn insert(&mut self, url: &str, texture: TextureHandle, cost: usize) -> Vec<String> {
        self.0.insert(crate::net::picture_key(url).to_string(), texture, cost)
    }

    fn next_frame(&mut self) {
        self.0.next_frame();
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

/// The shortest time between two frames on Wayland.
const FRAME_GAP: Duration = Duration::from_micros(6_900);
/// Windows can hide a window and show it again as it was, macOS hides the whole app; elsewhere
/// going to the tray closes it. On both the tray icon needs the event loop, which a closed window
/// would end.
const KEEP_HIDDEN_WINDOW: bool = cfg!(any(windows, target_os = "macos"));
/// The settings button calls for the Rewind this long after the start, for this long.
const REWIND_CALL_AFTER: f32 = 1.5;
const REWIND_CALL_FOR: f32 = 3.0;
/// Hiding takes the desktop a moment; until then a second click on "close" can still arrive.
const HIDE_SETTLE: Duration = Duration::from_secs(2);

/// Does the window live on Wayland?
pub fn on_wayland() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

/// Is the desktop logging out or shutting down?
fn session_ending() -> bool {
    #[cfg(target_os = "linux")]
    if std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|p| p.eq_ignore_ascii_case("KDE"))) {
        return crate::kwin::session_ending();
    }
    false
}

/// A size on disk, measured every few seconds on a thread of its own: walking a cache with
/// thousands of files must not stall the frame.
#[derive(Default)]
struct Measured {
    value: Arc<std::sync::atomic::AtomicU64>,
    busy: Arc<std::sync::atomic::AtomicBool>,
    at: Option<Instant>,
}

impl Measured {
    /// The last result (0 until there is one); starts a new measurement when it is due.
    fn get(&mut self, measure: impl FnOnce() -> u64 + Send + 'static) -> u64 {
        use std::sync::atomic::Ordering;
        let due = self.at.is_none_or(|at| at.elapsed() > Duration::from_secs(3));
        if due && !self.busy.swap(true, Ordering::SeqCst) {
            self.at = Some(Instant::now());
            let (value, busy) = (self.value.clone(), self.busy.clone());
            std::thread::spawn(move || {
                value.store(measure(), Ordering::Relaxed);
                busy.store(false, Ordering::SeqCst);
            });
        }
        self.value.load(Ordering::Relaxed)
    }

    /// Measure again at the next look (after the cache was cleared).
    fn reset(&mut self) {
        self.at = None;
    }
}

const PLAYER_HEIGHT: f32 = 88.0;
/// Height of the search field and the header buttons.
const HEADER_HEIGHT: f32 = 44.0;
/// Library width with covers only, and with names.
const LIBRARY_COLLAPSED: f32 = 72.0;
const LIBRARY_EXPANDED: f32 = 236.0;
const QUEUE_WIDTH: f32 = 330.0;

/// Lay out one area of the window: an optional glass card, padding, and a
/// child UI clipped to the card so nothing can spill over its edges.
fn section(
    ui: &mut egui::Ui,
    id: &str,
    rect: egui::Rect,
    fill: Option<Color32>,
    pad: egui::Vec2,
    add: impl FnOnce(&mut egui::Ui),
) {
    if let Some(fill) = fill {
        ui::paint_card(ui.painter(), rect, fill);
    }
    let inner = rect.shrink2(pad);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(id)
            .max_rect(inner)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    // clip at the vertical padding, so scrolled content never runs into the
    // rounded corners; sideways only the border is kept free
    // (without a card there is no edge to keep free: only keep it on screen)
    let clip = if fill.is_some() {
        egui::Rect::from_min_max(
            egui::pos2(rect.left() + 2.0, inner.top()),
            egui::pos2(rect.right() - 2.0, inner.bottom()),
        )
    } else {
        rect.expand(4.0)
    };
    child.set_clip_rect(clip.intersect(ui.clip_rect()));
    add(&mut child);
}

fn cover(
    ui: &mut egui::Ui,
    textures: &Textures,
    url: Option<&str>,
    size: f32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    paint_cover(ui, textures, url, rect);
    resp
}

fn paint_cover(
    ui: &egui::Ui,
    textures: &Textures,
    url: Option<&str>,
    rect: egui::Rect,
) {
    paint_cover_r(ui, textures, url, rect, 8.0);
}

fn paint_cover_r(
    ui: &egui::Ui,
    textures: &Textures,
    url: Option<&str>,
    rect: egui::Rect,
    radius: f32,
) {
    match url.and_then(|u| textures.get(u)) {
        Some(tex) => {
            egui::Image::new(egui::load::SizedTexture::new(tex.id(), rect.size()))
                .corner_radius(radius)
                .paint_at(ui, rect);
        }
        None => {
            ui.painter().rect_filled(rect, radius, CARD_HOVER);
        }
    }
}


enum TrackAction {
    Play,
    SetLiked(bool),
    AddToPlaylist { uuid: String, title: String },
    PlayNext,
    AddToQueue,
    Share(ShareTarget),
    OpenArtist(Artist),
    OpenAlbum(Album),
    /// Keep the song downloaded (true) or let it go.
    Download(bool),
    /// Take it out of the open playlist, at this place in it.
    RemoveFromPlaylist(usize),
}

struct TrackCtx<'a> {
    liked: &'a HashSet<u64>,
    playlists: &'a [Playlist],
    playing: bool,
    bars: [f32; VIZ_BARS],
    downloads: &'a crate::download::Downloads,
    offline: bool,
    /// The row's place in the open playlist, when it is one of the user's own (it can be taken out).
    remove_at: Option<usize>,
}

/// A desktop notification (Linux: `notify-send`, its arguments one by one).
fn notify(title: &str, body: &str) {
    #[cfg(target_os = "linux")]
    {
        let (title, body) = (title.to_string(), body.to_string());
        let _ = std::thread::Builder::new().name("oxytide-notify".into()).spawn(move || {
            let _ = std::process::Command::new("notify-send")
                .args(["--app-name=Oxytide", "--icon=oxytide", "--", &title, &body])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (title, body);
}

/// Today's year and month (UTC), without a date library.
fn today() -> (i32, u32) {
    let days = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86_400);
    civil_from_days(i64::try_from(days).unwrap_or(0))
}

/// Year and month of a day counted from 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (i32::try_from(year).unwrap_or(1970), u32::try_from(month).unwrap_or(1))
}

/// `1234567` as `1,234,567`.
fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}


/// One artist of a Rewind list; returns it when clicked.
fn rewind_artist_row(ui: &mut egui::Ui, textures: &Textures, rank: usize, artist: &Artist, streams: u64, want: &mut Vec<String>) -> Option<Artist> {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width().min(560.0), 50.0), egui::Sense::click());
    pointer_on_hover(&resp);
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(rect, 10.0, CARD);
    }
    let mid = rect.center().y;
    p.text(egui::pos2(rect.left() + 20.0, mid), egui::Align2::CENTER_CENTER, rank.to_string(), egui::FontId::proportional(14.0), TEXT_DIM);
    let url = artist.picture_url(160);
    paint_cover_r(ui, textures, url.as_deref(), egui::Rect::from_center_size(egui::pos2(rect.left() + 60.0, mid), egui::vec2(38.0, 38.0)), 19.0);
    if let Some(u) = url {
        want.push(u);
    }
    p.text(egui::pos2(rect.left() + 92.0, mid), egui::Align2::LEFT_CENTER, &artist.name, egui::FontId::proportional(14.5), ui::TEXT);
    p.text(egui::pos2(rect.right() - 14.0, mid), egui::Align2::RIGHT_CENTER, format!("{} streams", group_thousands(streams)), egui::FontId::proportional(12.5), TEXT_DIM);
    resp.clicked().then(|| artist.clone())
}

/// The months of a year as bars; returns the month clicked.
fn month_bars(ui: &mut egui::Ui, rewind: &crate::model::Rewind, picked: Option<u32>, grow: f32) -> Option<u32> {
    const NAMES: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let width = ui.available_width().min(720.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 150.0), egui::Sense::hover());
    let most = rewind.months.iter().map(|m| m.streams).max().unwrap_or(0).max(1);
    let slot = rect.width() / 12.0;
    let mut clicked = None;
    for (i, name) in NAMES.iter().enumerate() {
        let month = u32::try_from(i + 1).unwrap_or(1);
        let streams = rewind.months.iter().find(|m| m.month == month).map_or(0, |m| m.streams);
        let x = rect.left() + slot * (i as f32 + 0.5);
        let full = (rect.height() - 26.0) * (streams as f32 / most as f32) * grow;
        let bar = egui::Rect::from_min_max(egui::pos2(x - slot * 0.32, rect.bottom() - 22.0 - full.max(2.0)), egui::pos2(x + slot * 0.32, rect.bottom() - 22.0));
        let hit = egui::Rect::from_min_max(egui::pos2(x - slot * 0.5, rect.top()), egui::pos2(x + slot * 0.5, rect.bottom()));
        let resp = ui.interact(hit, ui.id().with(("month_bar", i)), egui::Sense::click());
        let on = picked == Some(month) || resp.hovered();
        let color = if streams == 0 { ui::with_alpha(TEXT_DIM, 40) } else if on { accent() } else { ui::with_alpha(accent(), 150) };
        ui.painter().rect_filled(bar, 5.0, color);
        ui.painter().text(egui::pos2(x, rect.bottom() - 9.0), egui::Align2::CENTER_CENTER, *name, egui::FontId::proportional(11.5), if on { ui::TEXT } else { TEXT_DIM });
        if streams > 0 {
            pointer_on_hover(&resp);
            let resp = resp.on_hover_text(format!("{} streams", group_thousands(streams)));
            if resp.clicked() {
                clicked = Some(month);
            }
        }
    }
    clicked
}

/// What kind of collection a playlist id is, for keeping it downloaded.
fn collection_kind(uuid: &str) -> &'static str {
    if uuid == LIKED_UUID {
        "liked"
    } else if uuid.starts_with("album:") {
        "album"
    } else {
        "playlist"
    }
}

/// The right-click menu of a track (list rows and the player).
fn track_menu(
    ui: &mut egui::Ui,
    track: &Track,
    liked: bool,
    ctx: &TrackCtx,
    action: &mut Option<(Track, TrackAction)>,
) {
    ui.set_min_width(230.0);
    let item = |icon: &str, label: &str| format!("{icon}  {label}");
    if ui.button(item(icons::PLAY, "Play")).clicked() {
        *action = Some((track.clone(), TrackAction::Play));
        ui.close_menu();
    }
    if ui.button(item(icons::QUEUE, "Play next")).clicked() {
        *action = Some((track.clone(), TrackAction::PlayNext));
        ui.close_menu();
    }
    if ui.button(item(icons::PLUS, "Add to queue")).clicked() {
        *action = Some((track.clone(), TrackAction::AddToQueue));
        ui.close_menu();
    }
    ui.separator();
    let like_label = if liked {
        "Remove from Liked Songs"
    } else {
        "Add to Liked Songs"
    };
    if ui.button(item(icons::HEART, like_label)).clicked() {
        *action = Some((track.clone(), TrackAction::SetLiked(!liked)));
        ui.close_menu();
    }
    ui.menu_button(item(icons::LIST_PLUS, "Add to playlist"), |ui| {
        ui.set_min_width(200.0);
        if ctx.playlists.is_empty() {
            ui.label(RichText::new("No playlists of your own").color(TEXT_DIM));
        }
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            for pl in ctx.playlists {
                if ui.button(ellipsize(&pl.title, 32)).clicked() {
                    *action = Some((
                        track.clone(),
                        TrackAction::AddToPlaylist {
                            uuid: pl.uuid.clone(),
                            title: pl.title.clone(),
                        },
                    ));
                    ui.close_menu();
                }
            }
        });
    });
    if let Some(index) = ctx.remove_at {
        if ui.button(RichText::new(item(icons::MINUS_CIRCLE, "Remove from this playlist")).color(ui::DANGER)).clicked() {
            *action = Some((track.clone(), TrackAction::RemoveFromPlaylist(index)));
            ui.close_menu();
        }
    }
    if ctx.downloads.signed_in() {
        let kept = ctx.downloads.status(track.id).is_some();
        let (icon, label) = if kept { (icons::TRASH, "Remove download") } else { (icons::DOWNLOAD_SIMPLE, "Download") };
        if ui.button(item(icon, label)).clicked() {
            *action = Some((track.clone(), TrackAction::Download(!kept)));
            ui.close_menu();
        }
    }
    ui.separator();
    if let Some(album) = track.album.as_ref().filter(|a| a.id != 0) {
        if ui.button(item(icons::VINYL_RECORD, "Go to album")).clicked() {
            let mut album = album.clone();
            if album.artists.is_empty() {
                album.artists = track.artist_list();
            }
            *action = Some((track.clone(), TrackAction::OpenAlbum(album)));
            ui.close_menu();
        }
    }
    let artists = track.artist_list();
    match artists.as_slice() {
        [] => {}
        [only] => {
            if ui.button(item(icons::MICROPHONE_STAGE, "Go to artist")).clicked() {
                *action = Some((track.clone(), TrackAction::OpenArtist(only.clone())));
                ui.close_menu();
            }
        }
        many => {
            ui.menu_button(item(icons::MICROPHONE_STAGE, "Go to artist"), |ui| {
                for artist in many {
                    if ui.button(ellipsize(&artist.name, 32)).clicked() {
                        *action = Some((track.clone(), TrackAction::OpenArtist(artist.clone())));
                        ui.close_menu();
                    }
                }
            });
        }
    }
    ui.separator();
    let mut target = None;
    ui.menu_button(item(icons::SHARE_NETWORK, "Share"), |ui| share_menu(ui, &mut target));
    if let Some(t) = target {
        *action = Some((track.clone(), TrackAction::Share(t)));
    }
}

/// Hovering "Share" opens one button per service.
fn share_menu(ui: &mut egui::Ui, target: &mut Option<ShareTarget>) {
    ui.set_min_width(190.0);
    for (icon, label, t) in [
        (icons::WAVES, "TIDAL", ShareTarget::Tidal),
        (icons::SPOTIFY_LOGO, "Spotify", ShareTarget::Spotify),
        (icons::YOUTUBE_LOGO, "YouTube", ShareTarget::Youtube),
        (icons::LINK, "All services", ShareTarget::All),
    ] {
        if ui.button(format!("{icon}  {label}")).clicked() {
            *target = Some(t);
            ui.close_menu();
        }
    }
}

fn track_row(
    ui: &mut egui::Ui,
    textures: &Textures,
    number: usize,
    track: &Track,
    is_current: bool,
    want: &mut Vec<String>,
    ctx: &TrackCtx,
    action: &mut Option<(Track, TrackAction)>,
) -> egui::Response {
    let url = track.cover_url(COVER_ROW);
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 54.0), egui::Sense::click());
    pointer_on_hover(&resp);
    // offline, songs that are not downloaded cannot play: they are shown faded
    let opacity = ui.opacity();
    if ctx.offline && !ctx.downloads.playable(track.id) {
        ui.multiply_opacity(0.4);
    }
    let hovered = ui.rect_contains_pointer(rect);
    if hovered {
        // the app gets the song ready in case it is clicked (see `prepare_hovered`)
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new(HOVERED_TRACK), track.id));
    }
    let painter = ui.painter();
    if is_current {
        ui::paint_current_row(painter, rect);
    } else if hovered {
        painter.rect_filled(rect, 10.0, CARD);
    }
    let mid = rect.center().y;
    let num_pos = egui::pos2(rect.left() + 24.0, mid);
    if is_current {
        playing_bars(ui, num_pos, 16.0, accent(), &ctx.bars, ctx.playing);
    } else if hovered {
        ui::paint_icon(painter, num_pos, icons::PLAY, 15.0, ui::TEXT, ui::fill_family());
    } else {
        painter.text(
            num_pos,
            egui::Align2::CENTER_CENTER,
            format!("{number}"),
            egui::FontId::proportional(12.5),
            TEXT_DIM,
        );
    }
    let cover_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 68.0, mid),
        egui::vec2(40.0, 40.0),
    );
    paint_cover(ui, textures, url.as_deref(), cover_rect);

    // wide rows get a separate album column
    let text_left = rect.left() + 100.0;
    let text_right = (rect.right() - 118.0).max(text_left + 1.0);
    let wide = rect.width() > 720.0;
    let title_right = if wide {
        text_left + (text_right - text_left) * 0.58
    } else {
        text_right
    };
    let text_rect = egui::Rect::from_min_max(
        egui::pos2(text_left, rect.top() + 7.0),
        egui::pos2(title_right, rect.bottom() - 7.0),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    child.spacing_mut().item_spacing.y = 1.0;
    let title = RichText::new(&track.title).size(14.5);
    let title = if is_current { title.color(accent()).strong() } else { title };
    child.add(egui::Label::new(title).truncate());
    if let Some(artist) = artist_links(&mut child, &track.artist_list(), 12.5, TEXT_DIM) {
        *action = Some((track.clone(), TrackAction::OpenArtist(artist)));
    }

    if wide {
        let album_rect = egui::Rect::from_min_max(
            egui::pos2(title_right + 16.0, rect.top()),
            egui::pos2(text_right, rect.bottom()),
        );
        let mut album_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(album_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        album_ui.add(
            egui::Label::new(RichText::new(track.album_title()).size(12.5).color(TEXT_DIM)).truncate(),
        );
    }

    ui.painter().text(
        egui::pos2(rect.right() - 14.0, mid),
        egui::Align2::RIGHT_CENTER,
        track.duration_label(),
        egui::FontId::monospace(12.5),
        TEXT_DIM,
    );

    // like heart (visible on hover or when liked)
    let liked = ctx.liked.contains(&track.id);
    let heart_rect = egui::Rect::from_center_size(
        egui::pos2(rect.right() - 92.0, mid),
        egui::vec2(30.0, 30.0),
    );
    let heart = ui.interact(heart_rect, resp.id.with("heart"), egui::Sense::click());
    if liked || hovered || heart.hovered() {
        pointer_on_hover(&heart);
        let color = if liked {
            accent()
        } else if heart.hovered() {
            ui::TEXT
        } else {
            TEXT_DIM
        };
        ui::paint_heart(ui.painter(), heart_rect.center(), 17.0, color, liked);
    }
    if heart.clicked() {
        *action = Some((track.clone(), TrackAction::SetLiked(!liked)));
    }

    download_mark(ui, egui::pos2(rect.right() - 64.0, mid), ctx.downloads.status(track.id));

    resp.context_menu(|ui| track_menu(ui, track, liked, ctx, action));

    if let Some(url) = url {
        want.push(url);
    }
    ui.set_opacity(opacity);
    resp
}

/// The small mark of a song's download beside its length.
fn download_mark(ui: &egui::Ui, center: egui::Pos2, status: Option<crate::download::Status>) {
    use crate::download::Status;
    let painter = ui.painter();
    match status {
        None => {}
        Some(Status::Saved) => ui::paint_icon(painter, center, icons::ARROW_CIRCLE_DOWN, 13.0, accent(), ui::fill_family()),
        Some(Status::Queued) => ui::paint_icon(painter, center, icons::CLOCK, 12.0, TEXT_DIM, egui::FontFamily::Proportional),
        Some(Status::Loading(f)) => {
            painter.circle_stroke(center, 5.5, egui::Stroke::new(1.5_f32, ui::with_alpha(TEXT_DIM, 90)));
            let n = 24;
            let points: Vec<egui::Pos2> = (0..=n)
                .map(|i| {
                    let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * f.clamp(0.02, 1.0) * i as f32 / n as f32;
                    center + 5.5 * egui::vec2(a.cos(), a.sin())
                })
                .collect();
            painter.add(egui::Shape::line(points, egui::Stroke::new(1.8_f32, accent())));
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        Some(Status::Failed(why)) => {
            ui::paint_icon(painter, center, icons::WARNING_CIRCLE, 13.0, ui::DANGER, egui::FontFamily::Proportional);
            let rect = egui::Rect::from_center_size(center, egui::vec2(16.0, 16.0));
            ui.interact(rect, ui.id().with(("dl_failed", center.x as i32, center.y as i32)), egui::Sense::hover()).on_hover_text(format!("Download failed: {why}"));
        }
    }
}

/// Artist names as individual links; returns the artist that was clicked.
fn artist_links(ui: &mut egui::Ui, artists: &[Artist], size: f32, color: Color32) -> Option<Artist> {
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.set_clip_rect(ui.clip_rect().intersect(ui.max_rect()));
        for (i, artist) in artists.iter().enumerate() {
            if i > 0 {
                ui.label(RichText::new(", ").size(size).color(color));
            }
            let resp = ui.add(
                egui::Label::new(RichText::new(&artist.name).size(size).color(color))
                    .sense(egui::Sense::click()),
            );
            if resp.hovered() {
                resp.ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                let y = resp.rect.bottom() - 1.0;
                ui.painter().line_segment(
                    [egui::pos2(resp.rect.left(), y), egui::pos2(resp.rect.right(), y)],
                    egui::Stroke::new(1.0_f32, ui::TEXT),
                );
            }
            if resp.clicked() {
                clicked = Some(artist.clone());
            }
        }
    });
    clicked
}

enum QueueClick {
    None,
    Play,
    Remove,
}

/// Small heading in the queue; returns true if its action link was clicked.
fn queue_heading(ui: &mut egui::Ui, title: &str, action: Option<&str>) -> bool {
    let mut clicked = false;
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        ui.label(RichText::new(title).strong().size(13.5).color(TEXT_DIM));
        if let Some(label) = action {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(8.0);
                let resp = ui.add(
                    egui::Label::new(RichText::new(label).size(12.5).color(TEXT_DIM)).sense(egui::Sense::click()),
                );
                pointer_on_hover(&resp);
                clicked = resp.clicked();
            });
        }
    });
    ui.add_space(2.0);
    clicked
}

/// One compact queue entry; the current track is not clickable.
fn queue_row(
    ui: &mut egui::Ui,
    textures: &Textures,
    track: &Track,
    current: bool,
    added_by: Option<&str>,
    want: &mut Vec<String>,
) -> QueueClick {
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), if added_by.is_some() { 62.0 } else { 50.0 }),
        if current { egui::Sense::hover() } else { egui::Sense::click() },
    );
    let hovered = ui.rect_contains_pointer(rect);
    if current {
        ui::paint_current_row(ui.painter(), rect);
    } else if hovered {
        pointer_on_hover(&resp);
        ui.painter().rect_filled(rect, 10.0, CARD);
    }
    let url = track.cover_url(COVER_ROW);
    let cover_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 30.0, rect.center().y),
        egui::vec2(38.0, 38.0),
    );
    paint_cover(ui, textures, url.as_deref(), cover_rect);
    if let Some(u) = url {
        want.push(u);
    }

    let text_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 58.0, rect.top() + 8.0),
        egui::pos2(rect.right() - 40.0, rect.bottom() - 6.0),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    child.spacing_mut().item_spacing.y = 1.0;
    let title = RichText::new(&track.title).size(14.0);
    child.add(egui::Label::new(if current { title.color(accent()).strong() } else { title }).truncate());
    child.add(egui::Label::new(RichText::new(track.artist_name()).size(12.0).color(TEXT_DIM)).truncate());
    if let Some(name) = added_by {
        child.add(egui::Label::new(RichText::new(format!("added by {name}")).size(10.5).color(TEXT_DIM)).truncate());
    }

    let mut result = QueueClick::None;
    if !current && hovered {
        let x_rect = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 20.0, rect.center().y),
            egui::vec2(28.0, 28.0),
        );
        let x = ui.interact(x_rect, resp.id.with("remove"), egui::Sense::click());
        pointer_on_hover(&x);
        let color = if x.hovered() { ui::DANGER } else { TEXT_DIM };
        ui::paint_icon(ui.painter(), x_rect.center(), icons::X, 16.0, color, egui::FontFamily::Proportional);
        if x.clicked() {
            result = QueueClick::Remove;
        }
    }
    if matches!(result, QueueClick::None) && resp.clicked() && !current {
        result = QueueClick::Play;
    }
    result
}

/// Vocals first, then writers, then producers, then the rest.
fn credit_priority(role: &str) -> u8 {
    let r = role.to_lowercase();
    if r.contains("vocal") || r.contains("singer") || r.contains("main artist") {
        0
    } else if r.contains("composer") || r.contains("lyricist") || r.contains("writer") {
        1
    } else if r.contains("producer") {
        2
    } else {
        3
    }
}

fn credit_role(role: &str) -> String {
    role.to_uppercase()
}

/// One import entry: checkbox, TIDAL match and status. True when clicked.
fn import_row(
    ui: &mut egui::Ui,
    textures: &Textures,
    item: &ImportItem,
    want: &mut Vec<String>,
) -> bool {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 54.0), egui::Sense::click());
    let selectable = item.found.is_some();
    if selectable {
        pointer_on_hover(&resp);
        if resp.hovered() {
            ui.painter().rect_filled(rect, 10.0, CARD);
        }
    }
    let mid = rect.center().y;
    let (glyph, family, color) = if item.selected {
        (icons::CHECK_SQUARE, ui::fill_family(), accent())
    } else {
        (icons::SQUARE, egui::FontFamily::Proportional, if selectable { TEXT_DIM } else { ui::LINE })
    };
    ui::paint_icon(ui.painter(), egui::pos2(rect.left() + 22.0, mid), glyph, 21.0, color, family);

    let cover_rect = egui::Rect::from_center_size(egui::pos2(rect.left() + 66.0, mid), egui::vec2(40.0, 40.0));
    let url = item.found.as_ref().and_then(|t| t.cover_url(COVER_ROW));
    paint_cover(ui, textures, url.as_deref(), cover_rect);
    if let Some(u) = url {
        want.push(u);
    }

    let text_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 98.0, rect.top() + 7.0),
        egui::pos2((rect.right() - 130.0).max(rect.left() + 99.0), rect.bottom() - 7.0),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    child.spacing_mut().item_spacing.y = 1.0;
    let dim = if selectable { ui::TEXT } else { TEXT_DIM };
    let (title, sub) = match &item.found {
        Some(t) if !item.sure => (
            t.title.clone(),
            format!("Spotify: {} – {}", item.src.title, item.src.artists),
        ),
        Some(t) => (t.title.clone(), t.artist_name()),
        None => (item.src.title.clone(), item.src.artists.clone()),
    };
    child.add(egui::Label::new(RichText::new(title).size(14.5).color(dim)).truncate());
    let sub_color = if item.found.is_some() && !item.sure { ui::WARN } else { TEXT_DIM };
    child.add(egui::Label::new(RichText::new(sub).size(12.5).color(sub_color)).truncate());

    let (status, status_color) = match (&item.found, item.checked, item.sure) {
        (Some(_), _, true) => ("sure", ui::OK),
        (Some(_), _, false) => ("unsure", ui::WARN),
        (None, true, _) => ("not found", ui::DANGER),
        (None, false, _) => ("searching…", TEXT_DIM),
    };
    ui.painter().text(
        egui::pos2(rect.right() - 14.0, mid),
        egui::Align2::RIGHT_CENTER,
        status,
        egui::FontId::proportional(12.5),
        status_color,
    );
    resp.clicked() && selectable
}

fn section_title(ui: &mut egui::Ui, title: &str) {
    ui.add_space(18.0);
    ui.label(RichText::new(title).strong().size(20.0));
    ui.add_space(6.0);
}

fn album_kind(album: &Album) -> &'static str {
    match album.kind.as_deref() {
        Some("EP") => "EP",
        Some("SINGLE") => "Single",
        _ => "Album",
    }
}

fn menu_item(ui: &mut egui::Ui, icon: &str, label: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), egui::Sense::click());
    pointer_on_hover(&resp);
    if resp.hovered() {
        ui.painter().rect_filled(rect, 8.0, CARD_HOVER);
    }
    ui::paint_icon(
        ui.painter(),
        egui::pos2(rect.left() + 22.0, rect.center().y),
        icon,
        17.0,
        TEXT_DIM,
        egui::FontFamily::Proportional,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 42.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(14.5),
        ui::TEXT,
    );
    resp
}

/// The green-to-cyan "liked songs" tile with a heart.
fn liked_art(ui: &mut egui::Ui, size: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    paint_liked_art(ui.painter(), rect, 12.0, 0);
    resp
}

/// The "liked songs" tile (the wallpaper's colours) with a heart, with rounded corners
/// like every other cover (so hover overlays line up with it).
/// `dim`: black overlay strength (0‥255), baked into the colours so it covers
/// exactly the same area as the art, down to the last edge pixel.
fn paint_liked_art(painter: &egui::Painter, rect: egui::Rect, radius: f32, dim: u8) {
    // the tile wears the colours of the wallpaper, so it follows the song like everything else
    let [a, mid, b] = ui::liked_colors();
    // colour at a point: bilinear blend of the four corner colours
    let color_at = |p: egui::Pos2| {
        let u = ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
        let v = ((p.y - rect.top()) / rect.height()).clamp(0.0, 1.0);
        let lerp = |x: Color32, y: Color32, t: f32| {
            Color32::from_rgb(
                (f32::from(x.r()) + (f32::from(y.r()) - f32::from(x.r())) * t) as u8,
                (f32::from(x.g()) + (f32::from(y.g()) - f32::from(x.g())) * t) as u8,
                (f32::from(x.b()) + (f32::from(y.b()) - f32::from(x.b())) * t) as u8,
            )
        };
        let c = lerp(lerp(a, mid, u), lerp(mid, b, u), v);
        let keep = 1.0 - f32::from(dim) / 255.0;
        Color32::from_rgb((f32::from(c.r()) * keep) as u8, (f32::from(c.g()) * keep) as u8, (f32::from(c.b()) * keep) as u8)
    };
    // outline of the rounded rectangle, as a fan around the centre
    let r = radius.min(rect.width() * 0.5).max(0.0);
    let corners = [
        (egui::pos2(rect.right() - r, rect.top() + r), -90.0f32),
        (egui::pos2(rect.right() - r, rect.bottom() - r), 0.0),
        (egui::pos2(rect.left() + r, rect.bottom() - r), 90.0),
        (egui::pos2(rect.left() + r, rect.top() + r), 180.0),
    ];
    let mut outline = Vec::new();
    for (centre, start) in corners {
        for step in 0..=8 {
            let angle = (start + step as f32 * 90.0 / 8.0).to_radians();
            outline.push(centre + egui::vec2(angle.cos(), angle.sin()) * r);
        }
    }
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.center(), color_at(rect.center()));
    for p in &outline {
        mesh.colored_vertex(*p, color_at(*p));
    }
    let n = outline.len() as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    painter.add(egui::Shape::mesh(mesh));
    ui::paint_icon(painter, rect.center(), icons::HEART, rect.width() * 0.46, BG, ui::fill_family());
}

/// Round play/pause button drawn over covers.
fn overlay_play(ui: &mut egui::Ui, center: egui::Pos2, radius: f32, pause: bool, id: egui::Id) -> egui::Response {
    let rect = egui::Rect::from_center_size(center, egui::vec2(radius * 2.0, radius * 2.0));
    let resp = ui.interact(rect, id, egui::Sense::click());
    pointer_on_hover(&resp);
    let r = if resp.hovered() { radius + 1.5 } else { radius };
    let painter = ui.painter();
    painter.circle_filled(center + egui::vec2(0.0, 1.5), r, Color32::from_black_alpha(70));
    painter.circle_filled(center, r, accent());
    let glyph = if pause { icons::PAUSE } else { icons::PLAY };
    ui::paint_icon(painter, center, glyph, radius * 0.95, BG, ui::fill_family());
    resp
}

/// Bars shown by the playing indicator.
const VIZ_BARS: usize = 5;

/// Condense the analyser's log-spaced spectrum (dB) into a few 0‥1 bar heights.
///
/// `reference` is an automatic gain: the loudest recent bar level, falling
/// slowly, so quiet and loud tracks both use the full height without pinning.
fn viz_bars(spectrum: &[f32; crate::eq::SPEC_BINS], reference: &mut f32, dt: f32) -> [f32; VIZ_BARS] {
    const RANGE_DB: f32 = 30.0;
    let per_bar = crate::eq::SPEC_BINS / VIZ_BARS;
    let mut levels = [0.0_f32; VIZ_BARS];
    let mut loudest = -100.0_f32;
    for (i, level) in levels.iter_mut().enumerate() {
        let group = &spectrum[i * per_bar..(i + 1) * per_bar];
        // mean level of the group (not its peak), with a mild treble lift
        *level = group.iter().sum::<f32>() / group.len() as f32 + i as f32 * 2.5;
        loudest = loudest.max(*level);
    }
    // jump up to new peaks, fall ~4 dB/s
    *reference = if loudest > *reference { loudest } else { (*reference - 4.0 * dt).max(loudest.max(-90.0)) };
    let mut bars = [0.0; VIZ_BARS];
    for (bar, level) in bars.iter_mut().zip(levels) {
        let t = ((level - (*reference - RANGE_DB)) / RANGE_DB).clamp(0.0, 1.0);
        *bar = t * t;
    }
    bars
}

/// A small live spectrum: "this is playing". Paused shows flat, low bars.
fn playing_bars(ui: &egui::Ui, center: egui::Pos2, height: f32, color: Color32, bars: &[f32; VIZ_BARS], live: bool) {
    let step = height * 0.3;
    for (i, level) in bars.iter().enumerate() {
        let h = height * if live { 0.12 + 0.88 * level } else { 0.14 };
        let x = center.x + (i as f32 - (VIZ_BARS as f32 - 1.0) / 2.0) * step;
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(x - height * 0.09, center.y + height * 0.5 - h),
                egui::pos2(x + height * 0.09, center.y + height * 0.5),
            ),
            1.0,
            color,
        );
    }
    if live {
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    }
}

fn playlist_menu(ui: &mut egui::Ui, st: &CardState, action: &mut Option<PlAction>) {
    ui.set_min_width(190.0);
    let (play_icon, play_label) = if st.playing_here && st.playing {
        (icons::PAUSE, "Pause")
    } else {
        (icons::PLAY, "Play")
    };
    if ui.button(format!("{play_icon}  {play_label}")).clicked() {
        *action = Some(PlAction::Play);
        ui.close_menu();
    }
    if ui.button(format!("{}  Open", icons::FOLDER_OPEN)).clicked() {
        *action = Some(PlAction::Open);
        ui.close_menu();
    }
    if st.shareable {
        ui.separator();
        let mut target = None;
        ui.menu_button(format!("{}  Share", icons::SHARE_NETWORK), |ui| share_menu(ui, &mut target));
        if let Some(t) = target {
            *action = Some(PlAction::Share(t));
        }
    }
    if st.own {
        ui.separator();
        if ui.button(format!("{}  Edit details", icons::PENCIL_SIMPLE)).clicked() {
            *action = Some(PlAction::Edit);
            ui.close_menu();
        }
        if ui
            .button(RichText::new(format!("{}  Delete", icons::TRASH)).color(ui::DANGER))
            .clicked()
        {
            *action = Some(PlAction::Delete);
            ui.close_menu();
        }
    }
}

/// A square media card (album, playlist, mix) or a round one (artist).
fn media_card(
    ui: &mut egui::Ui,
    textures: &Textures,
    url: Option<&str>,
    liked: bool,
    round: bool,
    title: &str,
    subtitle: &str,
    st: &CardState,
) -> Option<PlAction> {
    let card_w = 176.0;
    let img = card_w - 32.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(card_w, img + 74.0), egui::Sense::click());
    pointer_on_hover(&resp);
    let hovered = ui.rect_contains_pointer(rect);
    if hovered {
        ui.painter().rect_filled(rect, 14.0, CARD);
    }
    let art = egui::Rect::from_min_size(rect.min + egui::vec2(16.0, 14.0), egui::vec2(img, img));
    if liked {
        paint_liked_art(ui.painter(), art, 12.0, 0);
    } else {
        paint_cover_r(ui, textures, url, art, if round { img / 2.0 } else { 12.0 });
    }

    let mut action = None;
    let btn_center = egui::pos2(art.right() - 26.0, art.bottom() - 26.0);
    if hovered {
        let pause = st.playing_here && st.playing;
        if overlay_play(ui, btn_center, 20.0, pause, resp.id.with("play")).clicked() {
            action = Some(PlAction::Play);
        }
    } else if st.playing_here {
        ui.painter().circle_filled(btn_center, 17.0, accent());
        playing_bars(ui, btn_center, 17.0, BG, &st.bars, st.playing);
    }

    let text_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 16.0, art.bottom() + 8.0),
        egui::pos2(rect.right() - 12.0, rect.bottom() - 4.0),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(egui::Layout::top_down(if round { egui::Align::Center } else { egui::Align::Min })),
    );
    child.spacing_mut().item_spacing.y = 1.0;
    let t = RichText::new(title).strong().size(13.5);
    child.add(egui::Label::new(if st.playing_here { t.color(accent()) } else { t }).truncate());
    child.add(egui::Label::new(RichText::new(subtitle).size(12.0).color(TEXT_DIM)).truncate());

    resp.context_menu(|ui| playlist_menu(ui, st, &mut action));
    if action.is_none() && resp.clicked() {
        action = Some(PlAction::Open);
    }
    action
}

/// One entry of the library: cover (with play button on hover and the
/// visualizer while playing), title and subtitle.
#[allow(clippy::too_many_arguments)]
/// A square (or wide) button tile on the top bar. Dark and nearly opaque, so
/// the icon stays readable on every wallpaper colour.
/// A rounded-square glass button of the header, in the colours of the theme.
fn top_tile(
    ui: &egui::Ui,
    tile: egui::Rect,
    hovered: bool,
    active: bool,
    icon: &str,
    size: f32,
    color: Color32,
    family: egui::FontFamily,
) {
    let (fill, edge) = ui::glass_colors(hovered, active);
    let painter = ui.painter();
    let radius = egui::CornerRadius::same(14);
    painter.rect_filled(tile, radius, fill);
    painter.rect_stroke(tile, radius, egui::Stroke::new(1.0_f32, edge), egui::StrokeKind::Inside);
    // the icon takes a little of the accent too
    let ink = if active { color } else { ui::lerp_color(color, accent(), if hovered { 0.5 } else { 0.3 }) };
    ui::paint_icon(painter, tile.center(), icon, size, ink, family);
}

/// The home entry at the top of the library: a tile like the covers below it, with its name when open.
fn home_row(ui: &mut egui::Ui, active: bool, reveal: f32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 58.0), egui::Sense::click());
    pointer_on_hover(&resp);
    let resp = if reveal < 0.5 { resp.on_hover_text("Home") } else { resp };
    let hovered = ui.rect_contains_pointer(rect);
    if active {
        ui.painter().rect_filled(rect, 10.0, CARD_HOVER);
    } else if hovered {
        ui.painter().rect_filled(rect, 10.0, CARD);
    }
    let art_x = ((LIBRARY_COLLAPSED - 16.0 - 46.0) * 0.5).floor();
    let art = egui::Rect::from_min_size(rect.min + egui::vec2(art_x, 6.0), egui::vec2(46.0, 46.0));
    let fill = if active { ui::with_alpha(accent(), 46) } else { CARD_HOVER };
    ui.painter().rect_filled(art, 8.0, fill);
    ui.painter().rect_stroke(art, 8.0, egui::Stroke::new(1.0_f32, if active { ui::with_alpha(accent(), 140) } else { ui::EDGE }), egui::StrokeKind::Inside);
    let (color, family) = if active { (accent(), ui::fill_family()) } else { (ui::TEXT, egui::FontFamily::Proportional) };
    ui::paint_icon(ui.painter(), art.center(), icons::HOUSE, 24.0, color, family);
    if reveal > 0.05 {
        let fade = ui::with_alpha(if active { accent() } else { ui::TEXT }, (reveal.clamp(0.0, 1.0) * 255.0) as u8);
        ui.painter().text(
            egui::pos2(art.right() + 10.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "Home",
            egui::FontId::proportional(15.0),
            fade,
        );
    }
    resp.clicked()
}

fn library_row(
    ui: &mut egui::Ui,
    textures: &Textures,
    liked: bool,
    cover_url: Option<&str>,
    title: &str,
    subtitle: &str,
    selected: bool,
    st: &CardState,
    reveal: f32,
) -> Option<PlAction> {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 58.0), egui::Sense::click());
    pointer_on_hover(&resp);
    // collapsed: the name moves into a tooltip
    let resp = if reveal < 0.5 { resp.on_hover_text(title) } else { resp };
    let hovered = ui.rect_contains_pointer(rect);
    if selected {
        ui.painter().rect_filled(rect, 10.0, CARD_HOVER);
    } else if hovered {
        ui.painter().rect_filled(rect, 10.0, CARD);
    }
    // centred in the collapsed sidebar: (72 − 2 × 8 padding − 46) / 2
    let art_x = ((LIBRARY_COLLAPSED - 16.0 - 46.0) * 0.5).floor();
    let art = egui::Rect::from_min_size(rect.min + egui::vec2(art_x, 6.0), egui::vec2(46.0, 46.0));
    let collapsed = reveal < 0.5;
    // the dimming and the play button belong to the cover alone
    let over_art = ui.rect_contains_pointer(art);
    let dim = if over_art {
        120
    } else if st.playing_here {
        150
    } else {
        0
    };
    if liked {
        paint_liked_art(ui.painter(), art, 8.0, dim);
    } else {
        paint_cover_r(ui, textures, cover_url, art, 8.0);
        if dim > 0 {
            ui.painter().rect_filled(art, 8.0, Color32::from_black_alpha(dim));
        }
    }

    let mut action = None;
    if over_art {
        // collapsed: a click opens the playlist (a quick second click plays
        // it, see `library`); expanded: play button on the cover
        if !collapsed {
            let pause = st.playing_here && st.playing;
            if overlay_play(ui, art.center(), 15.0, pause, resp.id.with("play")).clicked() {
                action = Some(PlAction::Play);
            }
        } else if st.playing_here {
            playing_bars(ui, art.center(), 22.0, accent(), &st.bars, st.playing);
        }
    } else if st.playing_here {
        playing_bars(ui, art.center(), 22.0, accent(), &st.bars, st.playing);
    }

    let text_rect = egui::Rect::from_min_max(
        egui::pos2(art.right() + 10.0, rect.top() + 10.0),
        egui::pos2(rect.right() - 8.0, rect.bottom() - 8.0),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    child.spacing_mut().item_spacing.y = 2.0;
    // names fade in while the sidebar slides open
    let fade = |c: Color32| ui::with_alpha(c, (reveal.clamp(0.0, 1.0) * 255.0) as u8);
    let highlight = selected || st.playing_here;
    let t = RichText::new(title).size(14.0).color(fade(if highlight { accent() } else { ui::TEXT }));
    child.add(egui::Label::new(if highlight { t.strong() } else { t }).truncate());
    child.add(egui::Label::new(RichText::new(subtitle).size(12.0).color(fade(TEXT_DIM))).truncate());

    resp.context_menu(|ui| playlist_menu(ui, st, &mut action));
    if action.is_none()
        && resp.clicked() {
            action = Some(PlAction::Open);
        }
    action
}

/// Something different on every call (the clock's sub-second part).
fn clock_seed() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

/// Screenshot runs (debug builds): `OXYTIDE_SHOT_CLICK=x,y[,right|,down];x,y…` clicks at these
/// points (or turns the wheel down there) one after the other, the first 4 s after the start,
/// then every 1.5 s.
#[cfg(debug_assertions)]
fn shot_clicks(input: &mut egui::RawInput) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    static STEP: AtomicUsize = AtomicUsize::new(0);
    let Ok(spec) = std::env::var("OXYTIDE_SHOT_CLICK") else { return };
    let clicks: Vec<(egui::Pos2, Option<egui::PointerButton>)> = spec
        .split(';')
        .filter_map(|c| {
            let mut p = c.split(',');
            let (x, y) = (p.next()?.trim().parse().ok()?, p.next()?.trim().parse().ok()?);
            let button = match p.next().map(str::trim) {
                Some("right") => Some(egui::PointerButton::Secondary),
                Some("down") => None,
                _ => Some(egui::PointerButton::Primary),
            };
            Some((egui::pos2(x, y), button))
        })
        .collect();
    let elapsed = START.get_or_init(Instant::now).elapsed().as_secs_f32();
    let step = STEP.load(Ordering::Relaxed);
    let Some(&(pos, button)) = clicks.get(step / 3) else { return };
    if elapsed < 4.0 + 1.5 * (step / 3) as f32 {
        return;
    }
    // the pointer gets there first (a jump would count as a fling), then presses and releases
    input.events.push(egui::Event::PointerMoved(pos));
    match button {
        Some(button) if !step.is_multiple_of(3) => {
            input.events.push(egui::Event::PointerButton { pos, button, pressed: step % 3 == 1, modifiers: input.modifiers });
        }
        None if step % 3 == 1 => {
            input.events.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -800.0), modifiers: input.modifiers });
        }
        _ => {}
    }
    STEP.store(step + 1, Ordering::Relaxed);
}

/// How the songs of an open playlist or album are ordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListSort {
    /// As the playlist or album has them.
    Original,
    Title,
    Artist,
    Album,
    Length,
}

impl ListSort {
    const ALL: [(Self, &'static str); 5] =
        [(Self::Original, "Original order"), (Self::Title, "Title"), (Self::Artist, "Artist"), (Self::Album, "Album"), (Self::Length, "Length")];
}

/// The songs of a list as they are shown: the ones with every word of `filter` in their title,
/// artist or album, in the order `sort` (songs that are equal there keep their order).
/// Indices into `tracks`.
fn list_rows(tracks: &[Track], filter: &str, sort: ListSort) -> Vec<usize> {
    let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    let album = |t: &Track| t.album.as_ref().map_or_else(String::new, |a| a.title.to_lowercase());
    let mut rows: Vec<usize> = (0..tracks.len())
        .filter(|&i| {
            words.is_empty() || {
                let t = &tracks[i];
                let text = format!("{} {} {}", t.title.to_lowercase(), t.artist_name().to_lowercase(), album(t));
                words.iter().all(|w| text.contains(w.as_str()))
            }
        })
        .collect();
    match sort {
        ListSort::Original => {}
        ListSort::Title => rows.sort_by_cached_key(|&i| (tracks[i].title.to_lowercase(), i)),
        ListSort::Artist => rows.sort_by_cached_key(|&i| (tracks[i].artist_name().to_lowercase(), album(&tracks[i]), i)),
        ListSort::Album => rows.sort_by_cached_key(|&i| (album(&tracks[i]), i)),
        ListSort::Length => rows.sort_by_key(|&i| (tracks[i].duration, i)),
    }
    rows
}

/// A pseudo-random number in `0..n` (`0` for `n <= 1`).
/// Where to continue a song from after a restart: not for the first seconds (just start over) and
/// not for the last ones (it was over).
fn resume_position(saved: f64, duration: u32) -> Option<f64> {
    (duration > 0 && saved.is_finite() && saved > 2.0 && saved < f64::from(duration) - 3.0).then_some(saved)
}

/// 1.4 GB, 320 MB …
fn human_bytes(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} kB", b / 1e3)
    } else {
        format!("{bytes} B")
    }
}

/// Lines for the empty search field.
const SEARCH_HINTS: &[&str] = &[
    "What do you want to listen to?",
    "Search songs, artists, albums…",
    "Paste a Spotify, YouTube or TIDAL link…",
    "What's stuck in your head today?",
    "Find your next favourite song…",
    "Who are we listening to?",
    "Type a song, an artist, a mood…",
    "Looking for a vibe?",
    "Drop a link and I'll find it on TIDAL…",
    "Start typing, the music will follow…",
    "What's the soundtrack for right now?",
    "That one song you can't remember…",
    "Search the whole catalogue…",
    "An artist you've never heard of?",
    "Playlist for a late night drive?",
    "Name a song, any song…",
    "Something loud? Something quiet?",
    "Search, paste, press Enter…",
    "Hum it in your head, then type it…",
    "What was that chorus again?",
    "Find a song for this moment…",
    "Turn it up: what's next?",
    "Your next obsession is one search away…",
    "Albums, tracks, artists, playlists…",
    "Fresh ears? Try a new genre…",
    "Ready when you are…",
    "Press / to search from anywhere…",
    "Which era of music today?",
    "Search for a feeling…",
    "Let's find something good…",
];

/// A search hint other than `last` (`usize::MAX`: none yet).
fn next_search_hint(last: usize) -> usize {
    let n = SEARCH_HINTS.len();
    let mut pick = random_below(n);
    if pick == last {
        pick = (pick + 1 + random_below(n - 1)) % n;
    }
    pick
}

fn random_below(n: usize) -> usize {
    if n <= 1 {
        return 0;
    }
    let mixed = clock_seed().wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    (mixed >> 33) as usize % n
}

fn ellipsize(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut s: String = text.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

/// May `target` be handed to the desktop to open? Web pages, and folders of our own (the themes
/// folder); never other schemes (`file:`, `javascript:`, custom handlers) that a link in release
/// notes or a theme could name.
fn openable(target: &str) -> bool {
    if let Ok(url) = reqwest::Url::parse(target) {
        if matches!(url.scheme(), "https" | "http") && url.host_str().is_some_and(|h| !h.is_empty()) {
            return true;
        }
    }
    let path = std::path::Path::new(target);
    path.is_absolute() && path.is_dir()
}

pub(crate) fn open_url(url: &str) {
    if !openable(url) {
        // the scheme only: the rest of an address can carry tokens
        let scheme = url.split_once(':').map_or("?", |(s, _)| s);
        log::warn!("not opening a {scheme:?} address: only web pages and folders are opened");
        return;
    }
    #[cfg(target_os = "linux")]
    let child = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "macos")]
    let child = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let child = {
        // The URL goes straight to the shell's default browser handler: no
        // console window, and `&` in the query is not taken for a command separator.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
    };
    match child {
        // collect the helper when it ends, so it does not linger as a zombie
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => log::warn!("could not open a link: {e}"),
    }
}

#[cfg(test)]
mod open_tests {
    #[test]
    fn opens_only_web_pages_and_folders() {
        assert!(super::openable("https://tidal.com/browse/track/1"));
        assert!(super::openable("http://example.com/"));
        assert!(super::openable(&std::env::temp_dir().to_string_lossy()));
        for bad in ["file:///etc/passwd", "javascript:alert(1)", "smb://host/share", "tidal://x", "https://", "relative/dir", "/no/such/folder/here"] {
            assert!(!super::openable(bad), "{bad}");
        }
    }
}

/// Debug builds only: `OXYTIDE_SHOT=out.png` saves a screenshot of the app
/// window after a few seconds and quits. `OXYTIDE_SHOT_SEARCH=<text>` types
/// a search first; `OXYTIDE_SHOT_SETTINGS`, `_NOW` and `_QUEUE` open the
/// settings, the full-screen player and the queue; `_PLAY` pretends to play,
/// `_ARTIST=<id>` opens an artist page and `_PROFILE` the profile menu.
#[cfg(debug_assertions)]
mod debug_shot {
    use std::time::{Duration, Instant};

    use eframe::egui;

    #[derive(Default)]
    pub struct Shot {
        pub path: Option<String>,
        pub search: Option<String>,
        pub settings: bool,
        pub now: bool,
        pub queue: bool,
        pub play: bool,
        /// `OXYTIDE_SHOT_OPEN=<n>`: open the n-th playlist of the library (0 = liked songs).
        pub open: Option<usize>,
        /// `OXYTIDE_SHOT_AT=<seconds>`: where in the song the demo pretends to be.
        pub at: f64,
        pub started_play: bool,
        /// `OXYTIDE_SHOT_MOUSE=0.8,0.3`: the mouse over the full-screen cover, as a fraction of it.
        pub mouse: Option<(f32, f32)>,
        /// `OXYTIDE_SHOT_SKIP=<seconds>`: skip to the next song after this long (shows the liquid).
        pub skip_at: Option<f32>,
        pub skipped: bool,
        pub skip_by: usize,
        pub artist: Option<u64>,
        pub profile: bool,
        /// `OXYTIDE_SHOT_SIDEBAR=open|closed`
        pub sidebar: Option<bool>,
        pub started: Option<Instant>,
        pub requested: bool,
        pub prepared: bool,
    }

    impl Shot {
        pub fn from_env() -> Self {
            Self {
                path: std::env::var("OXYTIDE_SHOT").ok(),
                search: std::env::var("OXYTIDE_SHOT_SEARCH").ok(),
                settings: std::env::var("OXYTIDE_SHOT_SETTINGS").is_ok(),
                now: std::env::var("OXYTIDE_SHOT_NOW").is_ok(),
                queue: std::env::var("OXYTIDE_SHOT_QUEUE").is_ok(),
                play: std::env::var("OXYTIDE_SHOT_PLAY").is_ok(),
                open: std::env::var("OXYTIDE_SHOT_OPEN").ok().and_then(|v| v.parse().ok()),
                mouse: std::env::var("OXYTIDE_SHOT_MOUSE").ok().and_then(|v| {
                    let (a, b) = v.split_once(',')?;
                    Some((a.parse().ok()?, b.parse().ok()?))
                }),
                skip_by: std::env::var("OXYTIDE_SHOT_SKIPBY").ok().and_then(|v| v.parse().ok()).unwrap_or(1),
                skip_at: std::env::var("OXYTIDE_SHOT_SKIP").ok().and_then(|v| v.parse().ok()),
                at: std::env::var("OXYTIDE_SHOT_AT").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0),
                artist: std::env::var("OXYTIDE_SHOT_ARTIST").ok().and_then(|v| v.parse().ok()),
                profile: std::env::var("OXYTIDE_SHOT_PROFILE").is_ok(),
                sidebar: std::env::var("OXYTIDE_SHOT_SIDEBAR").ok().map(|v| v == "open"),
                ..Default::default()
            }
        }
    }

    impl super::App {
        pub(super) fn debug_shot(&mut self, ctx: &egui::Context) {
            let path = self.shot.path.clone();
            if path.is_none() && !crate::demo::enabled() {
                return;
            }
            let started = *self.shot.started.get_or_insert_with(Instant::now);
            if !self.shot.prepared && started.elapsed() > Duration::from_secs(2) {
                self.shot.prepared = true;
                // `OXYTIDE_SHOT_SCALE=1.25`: the interface size
                if let Some(scale) = std::env::var("OXYTIDE_SHOT_SCALE").ok().and_then(|v| v.parse().ok()) {
                    ctx.set_zoom_factor(scale);
                }
                // `OXYTIDE_SHOT_WINAMP=builtin|<skin.wsz>`, `OXYTIDE_SHOT_WINAMP_OPTS=double,shade,noeq,nopl,scope,remaining,menu`
                if let Ok(skin) = std::env::var("OXYTIDE_SHOT_WINAMP") {
                    if skin != "builtin" {
                        match crate::winamp::install(std::path::Path::new(&skin)) {
                            Ok(name) => self.cfg.winamp.skin = name,
                            Err(e) => log::warn!("shot skin: {e:#}"),
                        }
                    }
                    let opts = std::env::var("OXYTIDE_SHOT_WINAMP_OPTS").unwrap_or_default();
                    let w = &mut self.cfg.winamp;
                    w.double = opts.contains("double");
                    w.shade = opts.contains("shade");
                    w.equalizer = !opts.contains("noeq");
                    w.playlist = !opts.contains("nopl");
                    w.remaining = opts.contains("remaining");
                    if opts.contains("scope") {
                        w.vis = crate::config::VisMode::Oscilloscope;
                    }
                    self.cfg.eq.apply_gains(&[5.0, 4.0, 2.0, 0.0, -2.0, -1.0, 1.0, 3.0, 4.5, 5.0]);
                    self.cfg.eq.enabled = true;
                    self.enter_winamp(ctx);
                    if opts.contains("menu") {
                        if let Some(view) = self.winamp.as_mut() {
                            view.show_options(egui::pos2(12.0, 10.0));
                        }
                    }
                }
                if let Some(q) = self.shot.search.clone() {
                    self.search_query = q;
                    self.perform_search(false);
                    ctx.memory_mut(|m| m.request_focus(egui::Id::new("search_field")));
                }
                if let Ok(mode) = std::env::var("OXYTIDE_SHOT_LOGIN") {
                    // the sign-in screen (`code`: with a device code, `busy`: preparing)
                    self.user = None;
                    self.login_busy = mode == "busy";
                    if mode == "code" {
                        self.device_code = Some(super::DeviceCode {
                            user_code: "KQ7XM".into(),
                            uri: "https://link.tidal.com/KQ7XM".into(),
                            uri_complete: None,
                        });
                    }
                }
                if std::env::var_os("OXYTIDE_SHOT_EDIT").is_some() {
                    if let Some(pl) = self.playlists.iter().find(|p| p.uuid != super::LIKED_UUID).cloned() {
                        self.apply_pl_action(pl, super::PlAction::Edit);
                    }
                }
                self.settings_tab = match std::env::var("OXYTIDE_SHOT_TAB").as_deref() {
                    Ok("equalizer") => super::SettingsTab::Equalizer,
                    Ok("appearance") => super::SettingsTab::Appearance,
                    Ok("discord") => super::SettingsTab::Discord,
                    Ok("scrobbling") => super::SettingsTab::Scrobbling,
                    Ok("overlay") => super::SettingsTab::Overlay,
                    Ok("system") => super::SettingsTab::System,
                    Ok("downloads") => super::SettingsTab::Downloads,
                    Ok("jam") => super::SettingsTab::Jam,
                    Ok("shortcuts") => super::SettingsTab::Shortcuts,
                    Ok("account") => super::SettingsTab::Account,
                    _ => self.settings_tab,
                };
                if let Some(n) = self.shot.open {
                    if let Some(pl) = self.all_playlists().get(n).cloned() {
                        self.open_playlist_from(&pl);
                    }
                }
                if let Ok(filter) = std::env::var("OXYTIDE_SHOT_FILTER") {
                    self.list_filter = filter;
                }
                self.settings_open = self.shot.settings;
                self.now_open = self.shot.now;
                self.queue_open = self.shot.queue;
                self.profile_menu_open = self.shot.profile;
                // `OXYTIDE_SHOT_JAMTAB`: the queue panel on its jam tab (once a jam is on)
                self.jam_tab = std::env::var_os("OXYTIDE_SHOT_JAMTAB").is_some();
                match std::env::var("OXYTIDE_SHOT_DIALOG").as_deref() {
                    Ok("jamjoin") => self.dialog = Some(super::Dialog::JamJoin { code: "7K3M-Q9XA-B2CD-".into(), server: self.cfg.jam_server().to_string(), error: None }),
                    Ok("jamname") => self.dialog = Some(super::Dialog::JamName { name: String::new(), then: super::jam::JamIntent::Start { server: self.cfg.jam_server().to_string(), settings: crate::jam::room::Settings::default() } }),
                    Ok("jamstart") => self.dialog = Some(super::Dialog::JamStart { name: String::new(), server: self.cfg.jam_server().to_string(), direct: true }),
                    _ => {}
                }
                if let Some(open) = self.shot.sidebar {
                    // only for this run; not saved
                    self.cfg.sidebar_expanded = open;
                }
                if let Some(id) = self.shot.artist {
                    self.open_artist(id, None);
                }
                if std::env::var_os("OXYTIDE_SHOT_REWIND").is_some() {
                    self.open_rewind(Some(2026));
                    self.rewind_month = Some(11);
                }
                if self.shot.play && !crate::demo::enabled() {
                    // pretend to play (no sound): "playing" from the last source
                    self.playing = true;
                    self.playing_from = self.cfg.last_source.clone();
                }
            }
            if self.shot.prepared && std::env::var_os("OXYTIDE_SHOT_OFFLINE").is_some() {
                // (the demo's answers would count as being online again)
                self.offline = true;
            }
            if self.shot.prepared && std::env::var_os("OXYTIDE_SHOT_DOWNLOADS").is_some() && self.downloads.collections().is_empty() {
                // the open playlist kept for offline (once its songs are there): some songs saved,
                // two loading, the rest waiting
                if let Some(open) = self.open_playlist.clone().filter(|o| !o.tracks.is_empty()) {
                    let kind = super::collection_kind(&open.uuid);
                    self.downloads.demo(&open.tracks[..open.tracks.len().min(5)], &[]);
                    self.downloads.keep(crate::download::store::Collection { kind: kind.into(), id: open.uuid.clone(), title: open.title.clone(), cover: open.cover.clone(), tracks: open.tracks.clone() });
                    let loading: Vec<(u64, f32)> = open.tracks.iter().skip(5).take(2).zip([0.62, 0.18]).map(|(t, f)| (t.id, f)).collect();
                    self.downloads.demo(&[], &loading);
                }
            }
            // `OXYTIDE_SHOT_REALPLAY` with `OXYTIDE_DEMO_STREAM`: really play the open playlist
            if crate::demo::enabled() && std::env::var_os("OXYTIDE_SHOT_REALPLAY").is_some() && !self.shot.started_play && started.elapsed() > Duration::from_secs(2) {
                if let Some(open) = self.open_playlist.as_ref().filter(|o| !o.tracks.is_empty()) {
                    self.shot.started_play = true;
                    self.playing_from = Some(open.uuid.clone());
                    self.queue = open.tracks.clone();
                    // `last`: from the last song of the playlist (autoplay)
                    let last = std::env::var("OXYTIDE_SHOT_REALPLAY").is_ok_and(|v| v == "last");
                    self.queue_jump(if last { self.queue.len() - 1 } else { 0 });
                }
            }
            if crate::demo::enabled() && self.shot.play && !self.shot.started_play && started.elapsed() > Duration::from_secs(3) {
                // demo: queue what is on screen and stand in the middle of a song, without sound
                self.shot.started_play = true;
                let (uuid, tracks) = match &self.open_playlist {
                    Some(open) => (open.uuid.clone(), open.tracks.clone()),
                    None => (super::LIKED_UUID.to_string(), Vec::new()),
                };
                if !tracks.is_empty() {
                    self.playing_from = Some(uuid);
                    self.queue = tracks;
                    self.queue_index = 1.min(self.queue.len() - 1);
                    let track = self.queue[self.queue_index].clone();
                    self.duration = f64::from(track.duration);
                    self.position = self.shot.at;
                    self.current = Some(track);
                    self.playing = true;
                    self.finished = false;
                    self.loading = None;
                    self.now_quality = "HI_RES_LOSSLESS".into();
                }
            }
            if let Ok(n) = std::env::var("OXYTIDE_SHOT_EFFECT").unwrap_or_default().parse::<usize>() {
                self.cfg.cover_effect = crate::cover3d::CoverEffect::ALL[n % crate::cover3d::CoverEffect::ALL.len()];
            }
            if std::env::var_os("OXYTIDE_SHOT_UPDATE").is_some() && self.update.available.is_none() {
                // an update with release notes (screenshots of the update dialog)
                self.update.available = Some(crate::update::Release {
                    version: "9.9.9".into(),
                    notes: "## New\n- **Ink** cover transition: ink drops into the old cover and spreads in dark tendrils.\n- *Reflection* under the cover, plus a [holo foil](https://example.com) sheen.\n  - nested point with `inline code`\n- [x] Done thing\n- [ ] Open thing\n\n## Fixes\n1. The wave runs to the end.\n2. ~~Old bug~~ fixed.\n\n> Optional: switch the new effects off in Settings → Appearance.\n\n```\noxytide --version\n```\n\n| Platform | File |\n|---|---|\n| Linux | oxytide-linux-x86_64 |\n| Windows | oxytide-windows-x86_64.exe |\n".into(),
                    page: "https://example.com".into(),
                    asset: None,
                });
            }
            if let Ok(text) = std::env::var("OXYTIDE_SHOT_TOAST") {
                static SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if started.elapsed() > Duration::from_secs(2) && !SHOWN.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    self.toast = Some((text, Instant::now()));
                }
            }
            if let Ok(id) = std::env::var("OXYTIDE_SHOT_THEME") {
                self.cfg.theme = id;
            }
            if std::env::var_os("OXYTIDE_SHOT_FLUID").is_some() {
                self.cfg.fluid_backdrop = true;
            }
            if let Some((x, y)) = self.shot.mouse {
                self.cover3d.debug_pointer = Some(egui::vec2(x, y));
            }
            if let Some(at) = self.shot.skip_at {
                if !self.shot.skipped && started.elapsed().as_secs_f32() > at && !self.queue.is_empty() {
                    self.shot.skipped = true;
                    self.queue_index = (self.queue_index + self.shot.skip_by).min(self.queue.len() - 1);
                    let track = self.queue[self.queue_index].clone();
                    self.duration = f64::from(track.duration);
                    self.position = 0.0;
                    self.position_at = Instant::now();
                    self.current = Some(track);
                    self.cover_flood_secs = 3.0;
                    self.track_changed = Instant::now();
                }
            }
            // without a real stream nothing feeds the meters: the demo moves them itself
            let fake_meters = crate::demo::enabled() && self.playing && std::env::var_os("OXYTIDE_DEMO_STREAM").is_none();
            if fake_meters {
                // moving bars on the "playing" indicators
                let t = started.elapsed().as_secs_f32();
                for (i, bar) in self.viz.iter_mut().enumerate() {
                    let x = i as f32 / super::VIZ_BARS as f32;
                    *bar = (0.35 + 0.55 * ((t * 3.1 + i as f32 * 0.9).sin() * 0.5 + 0.5)) * (1.0 - x * 0.5);
                }
            }
            let Some(path) = path else {
                // no picture to take: frames only while the demo sets up or moves the meters
                if fake_meters || !self.shot.prepared {
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
                return;
            };
            let wait = std::env::var("OXYTIDE_SHOT_WAIT").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(6);
            if !self.shot.requested && started.elapsed() > Duration::from_secs(wait) {
                self.shot.requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            let image = ctx.input(|i| {
                i.raw.events.iter().find_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(image) = image {
                let [w, h] = image.size;
                let rgba: Vec<u8> = image.pixels.iter().flat_map(eframe::egui::Color32::to_array).collect();
                if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, rgba) {
                    let _ = buf.save(&path);
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_shows_the_songs_with_every_word_in_the_order_picked() {
        let song = |title: &str, artist: &str, album: &str, duration: u32| -> Track {
            serde_json::from_value(serde_json::json!({"id": duration, "title": title, "duration": duration, "artist": {"id": 1, "name": artist}, "album": {"id": 1, "title": album}})).unwrap()
        };
        let tracks = [
            song("Night Drive", "Marlow", "Blue Hours", 200),
            song("afterglow", "Kite Harbor", "Night Bloom", 150),
            song("Echo", "marlow", "Afterglow", 300),
            song("Static", "Velvet", "Blue Hours", 150),
        ];
        assert_eq!(list_rows(&tracks, "", ListSort::Original), [0, 1, 2, 3]);
        // any case, in title, artist or album; every word has to be there
        assert_eq!(list_rows(&tracks, "NIGHT", ListSort::Original), [0, 1]);
        assert_eq!(list_rows(&tracks, "marlow afterglow", ListSort::Original), [2]);
        assert_eq!(list_rows(&tracks, "  blue   hours ", ListSort::Original), [0, 3]);
        assert_eq!(list_rows(&tracks, "nothing", ListSort::Original), Vec::<usize>::new());
        assert_eq!(list_rows(&tracks, "", ListSort::Title), [1, 2, 0, 3]);
        // the same artist: by album
        assert_eq!(list_rows(&tracks, "", ListSort::Artist), [1, 2, 0, 3]);
        assert_eq!(list_rows(&tracks, "", ListSort::Album), [2, 0, 3, 1]);
        // equal lengths keep their order
        assert_eq!(list_rows(&tracks, "", ListSort::Length), [1, 3, 0, 2]);
        assert_eq!(list_rows(&tracks, "blue", ListSort::Length), [3, 0]);
    }

    #[test]
    fn songs_shuffled_in_later_come_after_the_rest_and_each_once() {
        let mut order: Vec<usize> = (0..50).collect();
        shuffle_with(&mut order, 12345);
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..50).collect::<Vec<_>>());
        assert_ne!(order, sorted);
    }

    #[test]
    fn side_buttons_navigate_once_without_leaking_pointer_state() {
        let ctx = egui::Context::default();
        let mut navigations = Vec::new();
        for button in [egui::PointerButton::Extra1, egui::PointerButton::Extra2] {
            // Press, hold/move, release: none of these may become a UI drag/click.
            for pressed in [Some(true), None, Some(false)] {
                let pos = egui::pos2(20.0, 30.0);
                let mut input = egui::RawInput::default();
                input.events.push(egui::Event::PointerMoved(pos));
                if let Some(pressed) = pressed {
                    input.events.push(egui::Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                navigation_input(&mut input, |button| navigations.push(button));
                let _ = ctx.run(input, |ctx| {
                    ctx.input(|i| {
                        assert!(!i.pointer.any_down());
                        assert!(!i.pointer.any_pressed());
                        assert!(!i.pointer.any_released());
                        assert!(!i.pointer.any_click());
                    });
                });
            }
        }
        assert_eq!(navigations, [egui::PointerButton::Extra1, egui::PointerButton::Extra2]);
    }

    #[test]
    fn side_button_filter_preserves_other_input_and_navigation_order() {
        let button_event = |button, pressed| egui::Event::PointerButton {
            pos: egui::pos2(20.0, 30.0),
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let ordinary = vec![
            button_event(egui::PointerButton::Primary, true),
            button_event(egui::PointerButton::Primary, false),
            button_event(egui::PointerButton::Secondary, true),
            button_event(egui::PointerButton::Middle, true),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 40.0),
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Text("search".into()),
        ];
        let mut input = egui::RawInput { events: ordinary.clone(), ..Default::default() };
        input.events.insert(1, button_event(egui::PointerButton::Extra2, true));
        input.events.insert(2, button_event(egui::PointerButton::Extra2, false));
        input.events.push(button_event(egui::PointerButton::Extra1, true));
        input.events.push(button_event(egui::PointerButton::Extra1, false));
        let mut navigations = Vec::new();
        navigation_input(&mut input, |button| navigations.push(button));
        assert_eq!(input.events, ordinary);
        assert_eq!(navigations, [egui::PointerButton::Extra2, egui::PointerButton::Extra1]);
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1500), "2 kB");
        assert_eq!(human_bytes(320_000_000), "320 MB");
        assert_eq!(human_bytes(1_450_000_000), "1.4 GB");
    }

    #[test]
    fn a_restart_continues_the_song_unless_it_barely_began_or_was_over() {
        assert_eq!(resume_position(95.5, 240), Some(95.5));
        assert_eq!(resume_position(1.0, 240), None, "just start over");
        assert_eq!(resume_position(0.0, 240), None);
        assert_eq!(resume_position(238.0, 240), None, "it was over");
        assert_eq!(resume_position(100.0, 0), None, "no length known");
        assert_eq!(resume_position(f64::NAN, 240), None);
    }

    #[test]
    fn the_search_hint_changes_at_every_start() {
        assert!(SEARCH_HINTS.len() >= 20);
        let unique: std::collections::HashSet<&&str> = SEARCH_HINTS.iter().collect();
        assert_eq!(unique.len(), SEARCH_HINTS.len(), "no duplicates");
        let mut last = usize::MAX;
        for _ in 0..300 {
            let next = next_search_hint(last);
            assert!(next < SEARCH_HINTS.len());
            assert_ne!(next, last);
            last = next;
        }
    }

    #[test]
    fn random_start_stays_in_range_and_varies() {
        assert_eq!(random_below(0), 0);
        assert_eq!(random_below(1), 0);
        let picks: std::collections::HashSet<usize> = (0..200)
            .map(|_| {
                std::thread::sleep(std::time::Duration::from_micros(150));
                random_below(10)
            })
            .collect();
        assert!(picks.iter().all(|&i| i < 10));
        assert!(picks.len() > 3, "{picks:?}");
    }
}

#[cfg(test)]
mod rewind_view_tests {
    use super::*;

    #[test]
    fn dates_and_numbers_read_right() {
        assert_eq!(civil_from_days(0), (1970, 1));
        assert_eq!(civil_from_days(20_436), (2025, 12));
        assert_eq!(civil_from_days(11_016), (2000, 2));
        assert_eq!(group_thousands(0), "0");
        assert_eq!(group_thousands(999), "999");
        assert_eq!(group_thousands(1_234_567), "1,234,567");
    }
}

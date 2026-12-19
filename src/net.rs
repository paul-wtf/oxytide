//! Background network worker. Owns the TIDAL client and runs it on a tokio
//! runtime, communicating with the UI thread over channels.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::runtime::Runtime;
use tokio::sync::mpsc::{self as tmpsc, Receiver as CmdReceiver, Sender as CmdSender};
use tokio::sync::Semaphore;

use crate::link::{self, Kind, Link, Service};
use crate::model::{Album, ImportTrack, ArtistPage, CreditGroup, Lyrics, Playlist, SearchResults, StreamInfo, Track};
use crate::tidal::{Poll, TidalClient, Tokens};

pub enum Cmd {
    /// Begin the device-code login flow.
    Login,
    /// Forget the sign-in (also in requests still under way).
    Logout,
    /// The best stream quality to ask for (`HI_RES_LOSSLESS`, `LOSSLESS`, `HIGH`, `LOW`).
    SetQuality(String),
    /// Load the signed-in user, their name and playlists.
    LoadUser,
    LoadPlaylist {
        uuid: String,
    },
    SetLiked {
        track_id: u64,
        liked: bool,
    },
    AddToPlaylist {
        uuid: String,
        title: String,
        track_id: u64,
    },
    /// Take a song out of an own playlist: the `occurrence`-th time it is in there (from 0).
    RemoveFromPlaylist {
        uuid: String,
        title: String,
        track_id: u64,
        occurrence: usize,
    },
    /// Change title, description and (optionally) the cover image of an own playlist.
    EditPlaylist {
        uuid: String,
        title: String,
        description: String,
        cover: Option<std::path::PathBuf>,
        /// Go back to the generated cover.
        remove_cover: bool,
    },
    DeletePlaylist {
        uuid: String,
    },
    CreatePlaylist {
        title: String,
    },
    /// Load personal mixes and editorial playlists.
    LoadHome,
    /// Tracks similar to this one, for autoplay.
    Radio {
        track_id: u64,
    },
    /// Load the liked-songs list (delivered as `PlaylistTracks` with uuid `liked`).
    LoadFavorites,
    Search(String),
    ResolveTrack {
        track_id: u64,
        /// For the next track (preloading), not for immediate playback.
        preload: bool,
    },
    Image(String),
    /// The pointer rests on a song: fetch its stream address and open a connection to where its
    /// bytes come from, so a click starts it at once.
    Prepare {
        track_id: u64,
    },
    /// TIDAL's listening activity of a year (`None`: the newest).
    LoadRewind {
        year: Option<i32>,
    },
    /// Look up the stream of a song to save, in `quality` or below.
    ResolveDownload {
        track_id: u64,
        quality: String,
    },
    /// Load an artist page (top tracks and releases).
    LoadArtist {
        id: u64,
    },
    /// Read a public Spotify playlist and start matching it on TIDAL.
    ImportSpotify {
        id: String,
        job: u64,
    },
    /// Internal: match track `index` of an import, then queue the next one.
    ImportStep {
        job: u64,
        tracks: Arc<Vec<ImportTrack>>,
        index: usize,
    },
    /// Create a TIDAL playlist from the chosen tracks.
    ImportCreate {
        title: String,
        track_ids: Vec<u64>,
    },
    /// What kind of release an album is (single, EP, album), for Discord.
    AlbumInfo {
        id: u64,
    },
    /// The picture of an artist, for Discord.
    ArtistPicture {
        id: u64,
    },
    /// Lyrics and credits for the full-screen player.
    LoadTrackInfo {
        track_id: u64,
    },
    /// Create a linkhop share link for a TIDAL URL and hand it back as `Ev::Copy`.
    Share {
        url: String,
        /// linkhop service id (`spotify`, `youtube_music`); empty for the page with all services.
        target: String,
    },
    /// Resolve a Spotify/TIDAL link to something we can open.
    OpenLink {
        link: Link,
        /// Show the result in the search view instead of opening/playing it.
        show: bool,
    },
}

/// What an external link points at, resolved on TIDAL.
pub enum Opened {
    Track(Box<Track>),
    Album(Box<Album>),
    Artist(Box<crate::model::Artist>),
    Playlist(Box<Playlist>),
}

pub enum Ev {
    DeviceCode {
        user_code: String,
        uri: String,
        uri_complete: Option<String>,
    },
    Tokens(Tokens),
    LoggedIn {
        user_id: u64,
        user_name: String,
        picture: Option<String>,
        country_code: String,
    },
    Playlists(Vec<Playlist>),
    PlaylistTracks {
        uuid: String,
        tracks: Vec<Track>,
    },
    Home(Vec<(String, Vec<Playlist>)>),
    /// A short success message for the UI toast.
    Info(String),
    Radio {
        track_id: u64,
        tracks: Vec<Track>,
    },
    /// Results for `query` (searches run side by side: only the latest query's count).
    Search {
        query: String,
        results: SearchResults,
    },
    /// The sign-in was refused and could not be renewed: sign in again.
    SessionExpired,
    Stream {
        track_id: u64,
        info: StreamInfo,
        preload: bool,
    },
    /// The stream of the track to play right now could not be fetched.
    StreamFailed {
        track_id: u64,
        message: String,
    },
    Image {
        url: String,
        width: usize,
        height: usize,
        rgba: Vec<u8>,
    },
    Artist(Box<ArtistPage>),
    ImportStart {
        job: u64,
        name: String,
        cover: Option<String>,
        tracks: Vec<ImportTrack>,
    },
    ImportMatch {
        job: u64,
        index: usize,
        track: Option<Box<Track>>,
        sure: bool,
    },
    Lyrics {
        track_id: u64,
        lyrics: Lyrics,
    },
    Credits {
        track_id: u64,
        groups: Vec<CreditGroup>,
    },
    /// What an album is (single, EP, album), when it came out and how many tracks it has;
    /// `None` if it could not be found out.
    /// An artist's picture (`None`: there is none, or it could not be loaded).
    ArtistPicture {
        id: u64,
        picture: Option<String>,
    },
    /// The next song could not be looked up for preloading.
    PreloadFailed {
        track_id: u64,
    },
    AlbumMeta {
        id: u64,
        meta: Option<crate::presence::AlbumMeta>,
    },
    /// Text for the clipboard.
    Copy(String),
    Open(Opened, bool),
    /// A link (e.g. a short link) turned out to be a Spotify playlist: import it.
    SpotifyPlaylist(String),
    Error(String),
    /// A request failed for lack of a connection.
    Offline,
    Rewind(Box<crate::model::Rewind>),
    /// The listening activity could not be loaded.
    RewindFailed(String),
    /// The stream of a song to save (or why there is none).
    DownloadStream {
        track_id: u64,
        info: Result<StreamInfo, String>,
    },
}

/// Commands waiting for the network worker at most; more means it is stuck, and the UI must not
/// pile up work behind it.
const QUEUED_COMMANDS: usize = 512;
/// Reads (stream addresses, pages, search) and cover downloads running at the same time.
const PARALLEL_READS: usize = 8;
const PARALLEL_IMAGES: usize = 6;

pub struct Net {
    tx: CmdSender<Cmd>,
    rx: Receiver<Ev>,
    _rt: Runtime,
}

impl Net {
    #[allow(clippy::needless_pass_by_value, reason = "the worker is handed its sign-in")]
    pub fn spawn(country_code: String, tokens: Tokens) -> anyhow::Result<Self> {
        let (cmd_tx, cmd_rx) = tmpsc::channel::<Cmd>(QUEUED_COMMANDS);
        let (ev_tx, ev_rx) = mpsc::channel::<Ev>();

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;

        let mut client = TidalClient::new(country_code)?;
        client.set_tokens(&tokens);

        // a refreshed sign-in is saved at once, whichever request needed it
        let sink = ev_tx.clone();
        client.on_tokens(Arc::new(move |tokens| {
            let _ = sink.send(Ev::Tokens(tokens));
        }));

        rt.spawn_blocking(|| {
            prune_cover_cache();
            crate::cache::prune();
        });
        #[cfg(debug_assertions)]
        if crate::demo::enabled() {
            rt.spawn(crate::demo::worker(cmd_rx, ev_tx));
            return Ok(Self { tx: cmd_tx, rx: ev_rx, _rt: rt });
        }
        rt.spawn(worker(client, cmd_rx, cmd_tx.clone(), ev_tx));

        Ok(Self {
            tx: cmd_tx,
            rx: ev_rx,
            _rt: rt,
        })
    }

    pub fn send(&self, cmd: Cmd) {
        if let Err(e) = self.tx.try_send(cmd) {
            log::warn!("network worker busy, request dropped: {}", match e {
                tmpsc::error::TrySendError::Full(_) => "queue full",
                tmpsc::error::TrySendError::Closed(_) => "worker gone",
            });
        }
    }

    pub fn try_recv(&self) -> Option<Ev> {
        self.rx.try_recv().ok()
    }
}

async fn worker(
    mut client: TidalClient,
    mut rx: CmdReceiver<Cmd>,
    tx: CmdSender<Cmd>,
    ev: Sender<Ev>,
) {
    let mut import_job = 0u64;
    let reads = Arc::new(Semaphore::new(PARALLEL_READS));
    let images = Arc::new(Semaphore::new(PARALLEL_IMAGES));
    let prepared = Prepared::default();
    // the worker is the only reader of its queue: it must never wait for room in it
    let requeue = |cmd: Cmd| {
        let tx = tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(cmd).await;
        });
    };
    while let Some(cmd) = rx.recv().await {
        // Reads that only fetch something run side by side on a copy of the client (it shares
        // the sign-in), so starting a song never waits for a slow artist page or an import.
        // Edits stay in this loop, one after the other, in the order they were made.
        let cmd = match cmd {
            // covers: from disk at once, downloads a few at a time; never behind other commands
            Cmd::Image(url) => {
                tokio::spawn(fetch_image(client.http(), url, ev.clone(), images.clone()));
                continue;
            }
            Cmd::ResolveTrack { .. }
            | Cmd::ResolveDownload { .. }
            | Cmd::LoadRewind { .. }
            | Cmd::LoadTrackInfo { .. }
            | Cmd::LoadPlaylist { .. }
            | Cmd::LoadArtist { .. }
            | Cmd::Radio { .. }
            | Cmd::AlbumInfo { .. }
            | Cmd::ArtistPicture { .. }
            | Cmd::OpenLink { .. }
            | Cmd::Prepare { .. }
            | Cmd::LoadHome
            | Cmd::LoadFavorites
            | Cmd::Search(_) => {
                let (client, ev, reads, prepared) = (client.clone(), ev.clone(), reads.clone(), prepared.clone());
                tokio::spawn(async move {
                    let Ok(_turn) = reads.acquire_owned().await else { return };
                    read_only(client, cmd, ev, &prepared).await;
                });
                continue;
            }
            other => other,
        };
        match cmd {
            Cmd::Login => login(&mut client, &ev).await,
            Cmd::Logout => client.clear_tokens(),
            Cmd::SetQuality(quality) => {
                client.set_max_quality(&quality);
                prepared.clear();
            }
            Cmd::LoadUser => load_user(&mut client, &ev).await,
            Cmd::ResolveTrack { .. }
            | Cmd::ResolveDownload { .. }
            | Cmd::LoadRewind { .. }
            | Cmd::LoadTrackInfo { .. }
            | Cmd::LoadPlaylist { .. }
            | Cmd::LoadArtist { .. }
            | Cmd::Radio { .. }
            | Cmd::AlbumInfo { .. }
            | Cmd::ArtistPicture { .. }
            | Cmd::OpenLink { .. }
            | Cmd::Prepare { .. }
            | Cmd::LoadHome
            | Cmd::LoadFavorites
            | Cmd::Image(_)
            // answered on their own task above
            | Cmd::Search(_) => {}
            Cmd::SetLiked { track_id, liked } => {
                if let Err(e) = client.set_liked(track_id, liked).await {
                    send_error(&ev, &e);
                    // resync the liked list so the hearts show the real state
                    if let Some(id) = client.user_id {
                        if let Ok(tracks) = client.favorite_tracks(id).await {
                            send_tracks(&ev, "liked".into(), tracks);
                        }
                    }
                }
            }
            Cmd::AddToPlaylist { uuid, title, track_id } => {
                match client.add_to_playlist(&uuid, track_id).await {
                    Ok(true) => {
                        let _ = ev.send(Ev::Info(format!("Added to “{title}”")));
                        if let Ok(tracks) = client.collection_tracks(&uuid).await {
                            send_tracks(&ev, uuid, tracks);
                        }
                        if let Some(id) = client.user_id {
                            if let Ok(list) = client.user_playlists(id).await {
                                crate::cache::write("playlists", &list);
                                let _ = ev.send(Ev::Playlists(list));
                            }
                        }
                    }
                    Ok(false) => {
                        let _ = ev.send(Ev::Info(format!("Already in “{title}”")));
                    }
                    Err(e) => send_error(&ev, &e),
                }
            }
            Cmd::RemoveFromPlaylist { uuid, title, track_id, occurrence } => {
                match client.remove_from_playlist(&uuid, track_id, occurrence).await {
                    Ok(true) => {
                        let _ = ev.send(Ev::Info(format!("Removed from “{title}”")));
                    }
                    Ok(false) => {
                        let _ = ev.send(Ev::Info(format!("It was no longer in “{title}”")));
                    }
                    Err(e) => send_error(&ev, &e),
                }
                // the app took it out already: the real list from TIDAL puts that right if need be
                if let Ok(tracks) = client.collection_tracks(&uuid).await {
                    send_tracks(&ev, uuid, tracks);
                }
                if let Some(id) = client.user_id {
                    if let Ok(list) = client.user_playlists(id).await {
                        crate::cache::write("playlists", &list);
                        let _ = ev.send(Ev::Playlists(list));
                    }
                }
            }
            Cmd::EditPlaylist { uuid, title, description, cover, remove_cover } => {
                let result = async {
                    client.update_playlist(&uuid, &title, &description).await?;
                    if let Some(path) = cover {
                        let bytes = tokio::fs::read(&path)
                            .await
                            .map_err(|e| anyhow::anyhow!("Could not read the image ({e})"))?;
                        client.set_playlist_cover(&uuid, &bytes).await?;
                    } else if remove_cover {
                        client.remove_playlist_cover(&uuid).await?;
                    }
                    Ok(())
                }
                .await;
                finish_playlist_edit(&mut client, &ev, result, "Playlist updated").await;
            }
            Cmd::DeletePlaylist { uuid } => {
                let result = client.delete_playlist(&uuid).await;
                finish_playlist_edit(&mut client, &ev, result, "Playlist deleted").await;
            }
            Cmd::CreatePlaylist { title } => {
                let result = client.create_playlist(&title).await.map(|_| ());
                finish_playlist_edit(&mut client, &ev, result, "Playlist created").await;
            }
            Cmd::ImportSpotify { id, job } => {
                import_job = job;
                let fetched = crate::import::fetch_embed(&client.http(), "playlist", &id).await;
                match fetched {
                    Ok(embed) if embed.tracks.is_empty() => {
                        send_error(&ev, &anyhow::anyhow!("The Spotify playlist is empty or not public"));
                    }
                    Ok(embed) => {
                        let tracks = Arc::new(embed.tracks.clone());
                        let _ = ev.send(Ev::ImportStart {
                            job,
                            name: embed.name,
                            cover: embed.cover,
                            tracks: embed.tracks,
                        });
                        requeue(Cmd::ImportStep { job, tracks, index: 0 });
                    }
                    Err(e) => send_error(&ev, &e),
                }
            }
            Cmd::ImportStep { job, tracks, index } => {
                // a newer import replaced this one
                if job != import_job || index >= tracks.len() {
                    continue;
                }
                let src = &tracks[index];
                let found = find_on_tidal(&mut client, src).await;
                let sure = found.as_ref().is_some_and(|f| f.1);
                let _ = ev.send(Ev::ImportMatch {
                    job,
                    index,
                    track: found.map(|f| Box::new(f.0)),
                    sure,
                });
                requeue(Cmd::ImportStep { job, tracks, index: index + 1 });
            }
            Cmd::ImportCreate { title, track_ids } => {
                let count = track_ids.len();
                let result = async {
                    let uuid = client.create_playlist(&title).await?;
                    client.add_tracks(&uuid, &track_ids).await
                }
                .await;
                let message = format!("Playlist “{title}” created with {count} tracks");
                finish_playlist_edit(&mut client, &ev, result, &message).await;
            }
            Cmd::Share { url, target } => {
                let http = client.http();
                let ev = ev.clone();
                tokio::spawn(async move {
                    let shared = linkhop(&http, &url, target.is_empty()).await.and_then(|v| {
                        let found = if target.is_empty() {
                            v.pointer("/share/url")
                        } else if v.pointer(&format!("/targets/{target}/status")).and_then(|s| s.as_str()) == Some("ok") {
                            v.pointer(&format!("/targets/{target}/url"))
                        } else {
                            None
                        };
                        found
                            .and_then(|u| u.as_str())
                            .map(str::to_string)
                            .ok_or_else(|| anyhow::anyhow!("not found there"))
                    });
                    let _ = ev.send(match shared {
                        Ok(url) => Ev::Copy(url),
                        Err(e) => Ev::Error(format!("Sharing failed: {e}")),
                    });
                });
            }

        }
    }
}

/// Stream addresses fetched ahead of a click (and the last ones played), for a minute: the
/// addresses are signed for a limited time.
#[derive(Clone, Default)]
struct Prepared(Arc<std::sync::Mutex<HashMap<u64, (StreamInfo, std::time::Instant)>>>);

const PREPARED_FOR: Duration = Duration::from_secs(60);
const PREPARED_MAX: usize = 32;

impl Prepared {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, (StreamInfo, std::time::Instant)>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn get(&self, track_id: u64) -> Option<StreamInfo> {
        self.lock().get(&track_id).filter(|(_, at)| at.elapsed() < PREPARED_FOR).map(|(info, _)| info.clone())
    }

    fn put(&self, track_id: u64, info: StreamInfo) {
        let mut map = self.lock();
        map.retain(|_, (_, at)| at.elapsed() < PREPARED_FOR);
        if map.len() >= PREPARED_MAX {
            if let Some(oldest) = map.iter().min_by_key(|(_, (_, at))| *at).map(|(id, _)| *id) {
                map.remove(&oldest);
            }
        }
        map.insert(track_id, (info, std::time::Instant::now()));
    }

    fn clear(&self) {
        self.lock().clear();
    }
}

/// The commands that only read: each runs on its own copy of the client.
async fn read_only(mut client: TidalClient, cmd: Cmd, ev: Sender<Ev>, prepared: &Prepared) {
    match cmd {
        Cmd::OpenLink { link, show } => open_link(&mut client, &ev, link, show).await,
        Cmd::LoadHome => load_home(&mut client, &ev).await,
        Cmd::LoadFavorites => match client.user_id {
            Some(id) => match client.favorite_tracks(id).await {
                Ok(tracks) => {
                    send_tracks(&ev, "liked".to_string(), tracks);
                }
                Err(e) => send_error(&ev, &e),
            },
            None => send_error(&ev, &anyhow::anyhow!("not signed in")),
        },
        Cmd::Prepare { track_id } => {
            let info = match prepared.get(track_id) {
                Some(info) => info,
                None => match client.stream_info(track_id).await {
                    Ok(info) => {
                        prepared.put(track_id, info.clone());
                        info
                    }
                    Err(e) => {
                        log::debug!("could not prepare {track_id}: {}", crate::http::describe(&e));
                        return;
                    }
                },
            };
            crate::audio::warm(&info.source);
        }
        Cmd::LoadPlaylist { uuid } => match client.collection_tracks(&uuid).await {
            Ok(tracks) => send_tracks(&ev, uuid, tracks),
            Err(e) => send_error(&ev, &e),
        },
        Cmd::ResolveTrack { track_id, preload } => match match prepared.get(track_id) {
            Some(info) => Ok(info),
            None => client.stream_info(track_id).await.inspect(|info| prepared.put(track_id, info.clone())),
        } {
            Ok(info) => {
                let _ = ev.send(Ev::Stream { track_id, info, preload });
            }
            Err(e) if crate::tidal::is_session_expired(&e) => {
                let _ = ev.send(Ev::SessionExpired);
                if !preload {
                    let _ = ev.send(Ev::StreamFailed { track_id, message: crate::http::redact(&e.to_string()) });
                }
            }
            // the app tries again a little later
            Err(e) if preload => {
                log::warn!("preload resolve failed: {}", crate::http::describe(&e));
                if is_offline(&e) {
                    let _ = ev.send(Ev::Offline);
                }
                let _ = ev.send(Ev::PreloadFailed { track_id });
            }
            Err(e) => {
                log::warn!("stream failed: {}", crate::http::describe(&e));
                if is_offline(&e) {
                    let _ = ev.send(Ev::Offline);
                }
                let _ = ev.send(Ev::StreamFailed { track_id, message: crate::http::redact(&e.to_string()) });
            }
        },
        Cmd::LoadRewind { year } => match client.rewind(year).await {
            Ok(rewind) => {
                crate::cache::write(&format!("rewind-{}", rewind.year), &rewind);
                let _ = ev.send(Ev::Rewind(Box::new(rewind)));
            }
            Err(e) => {
                log::warn!("rewind failed: {}", crate::http::describe(&e));
                if is_offline(&e) {
                    let _ = ev.send(Ev::Offline);
                }
                let _ = ev.send(Ev::RewindFailed(crate::http::redact(&e.to_string())));
            }
        },
        Cmd::ResolveDownload { track_id, quality } => {
            let info = match client.download_info(track_id, &quality).await {
                Ok(info) => Ok(info),
                Err(e) => {
                    log::warn!("download lookup failed: {}", crate::http::describe(&e));
                    if is_offline(&e) {
                        let _ = ev.send(Ev::Offline);
                    }
                    Err(crate::http::redact(&e.to_string()))
                }
            };
            let _ = ev.send(Ev::DownloadStream { track_id, info });
        }
        Cmd::LoadTrackInfo { track_id } => {
            let lyrics = client.lyrics(track_id).await.unwrap_or_else(|e| {
                log::warn!("lyrics failed: {}", crate::http::describe(&e));
                Lyrics::default()
            });
            let _ = ev.send(Ev::Lyrics { track_id, lyrics });
            let groups = client.credits(track_id).await.unwrap_or_else(|e| {
                log::warn!("credits failed: {}", crate::http::describe(&e));
                Vec::new()
            });
            let _ = ev.send(Ev::Credits { track_id, groups });
        }
        Cmd::LoadArtist { id } => load_artist(&mut client, &ev, id).await,
        Cmd::Radio { track_id } => match client.track_radio(track_id).await {
            Ok(tracks) => {
                let _ = ev.send(Ev::Radio { track_id, tracks });
            }
            Err(e) => log::warn!("radio failed: {}", crate::http::describe(&e)),
        },
        Cmd::AlbumInfo { id } => {
            let meta = match client.album_info(id).await {
                Ok(album) => Some(crate::presence::AlbumMeta {
                    year: album.year().unwrap_or_default().to_string(),
                    tracks: album.number_of_tracks.unwrap_or(0),
                    kind: album.kind,
                }),
                Err(e) => {
                    log::warn!("album info failed: {}", crate::http::describe(&e));
                    None
                }
            };
            let _ = ev.send(Ev::AlbumMeta { id, meta });
        }
        Cmd::ArtistPicture { id } => {
            let picture = match client.artist_info(id).await {
                Ok(artist) => artist.picture,
                Err(e) => {
                    log::warn!("artist picture failed: {}", crate::http::describe(&e));
                    None
                }
            };
            let _ = ev.send(Ev::ArtistPicture { id, picture });
        }
        Cmd::Search(query) => match client.search(&query).await {
            Ok(results) => {
                let _ = ev.send(Ev::Search { query, results });
            }
            Err(e) => send_error(&ev, &e),
        },
        _ => {}
    }
}

/// Ask linkhop (<https://linkhop.paul.wtf>) to convert a music link.
async fn linkhop(http: &reqwest::Client, url: &str, share: bool) -> anyhow::Result<serde_json::Value> {
    let mut query = vec![("url", url)];
    if share {
        query.push(("share", "true"));
    }
    let resp = http
        .get("https://linkhop.paul.wtf/api/v1/convert")
        .query(&query)
        .timeout(Duration::from_secs(30))
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("linkhop answered with {}", resp.status());
    }
    crate::http::json(resp, crate::http::MAX_API).await
}

/// Find the TIDAL track for a Spotify track: the most specific search first,
/// then looser ones, and a network hiccup gets one more try.
async fn find_on_tidal(client: &mut TidalClient, src: &ImportTrack) -> Option<(Track, bool)> {
    let mut best: Option<(Track, bool)> = None;
    for query in crate::import::search_queries(src) {
        let mut results = client.search(&query).await;
        if results.is_err() {
            tokio::time::sleep(Duration::from_millis(600)).await;
            results = client.search(&query).await;
        }
        let results = match results {
            Ok(r) => r,
            Err(e) => {
                log::warn!("import search failed: {}", crate::http::describe(&e));
                continue;
            }
        };
        if let Some((i, sure)) = crate::import::best_match(src, &results.tracks) {
            let found = (results.tracks[i].clone(), sure);
            if sure {
                return Some(found);
            }
            best.get_or_insert(found);
        }
    }
    best
}

/// Follow a short link (`spotify.link/…`) to the page it points at.
async fn resolve_short(http: &reqwest::Client, url: &str) -> anyhow::Result<Link> {
    let resp = http
        .get(url)
        .header("User-Agent", "Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0")
        .timeout(Duration::from_secs(20))
        .send()
        .await?;
    if let Some(link) = link::parse(resp.url().as_str()) {
        if link.service != Service::SpotifyShort {
            return Ok(link);
        }
    }
    // some short links answer with a page that names the target
    let body = crate::http::text(resp, crate::http::MAX_PAGE).await.unwrap_or_default();
    body.split(|c: char| c == '"' || c == '\'' || c == '<' || c == '>' || c.is_whitespace())
        .filter(|w| w.contains("open.spotify.com/") || w.starts_with("spotify:"))
        .map(|w| w.replace("\\u002F", "/").replace("&amp;", "&"))
        .find_map(|w| link::parse(&w))
        .ok_or_else(|| anyhow::anyhow!("The short link leads nowhere"))
}

async fn open_link(client: &mut TidalClient, ev: &Sender<Ev>, link: Link, show: bool) {
    let link = if link.service == Service::SpotifyShort {
        match resolve_short(&client.http(), &link.id).await {
            Ok(l) => l,
            Err(e) => return send_error(ev, &e),
        }
    } else {
        link
    };
    if link.service == Service::Spotify && link.kind == Kind::Playlist {
        let _ = ev.send(Ev::SpotifyPlaylist(link.id));
        return;
    }
    let tidal = if link.service == Service::Tidal {
        link
    } else {
        let url = match link.service {
            Service::Linkhop => format!("https://linkhop.paul.wtf/api/v1/c/{}", link.id),
            _ => format!(
                "https://linkhop.paul.wtf/api/v1/convert?url={}",
                urlencode(&link.url())
            ),
        };
        let found = linkhop_get(&client.http(), &url).await.ok().and_then(|v| {
            // a link that already points at TIDAL needs no matching
            let tidal_url = if v.pointer("/source/service").and_then(|s| s.as_str()) == Some("tidal") {
                v.pointer("/source/url")?.as_str()?
            } else {
                let target = v.pointer("/targets/tidal")?;
                if target.get("status")?.as_str()? != "ok" {
                    return None;
                }
                target.get("url")?.as_str()?
            };
            link::parse(tidal_url)
        });
        if let Some(l) = found { l } else {
            // linkhop is down or doesn't know it: match it on TIDAL ourselves
            if link.service == Service::Spotify {
                match spotify_fallback(client, &link).await {
                    Ok(opened) => {
                        let _ = ev.send(Ev::Open(opened, show));
                        return;
                    }
                    Err(e) => log::warn!("spotify fallback failed: {}", crate::http::describe(&e)),
                }
            }
            let _ = ev.send(Ev::Error("This link was not found on TIDAL".into()));
            return;
        }
    };
    let opened = match (tidal.kind, tidal.id.parse::<u64>()) {
        (Kind::Playlist, _) => client.playlist(&tidal.id).await.map(|p| Opened::Playlist(Box::new(p))),
        (_, Err(_)) => Err(anyhow::anyhow!("invalid link")),
        (Kind::Track, Ok(id)) => client.track(id).await.map(|t| Opened::Track(Box::new(t))),
        (Kind::Album, Ok(id)) => client.album(id).await.map(|a| Opened::Album(Box::new(a))),
        (Kind::Artist, Ok(id)) => client.artist_info(id).await.map(|a| Opened::Artist(Box::new(a))),
    };
    match opened {
        Ok(o) => {
            let _ = ev.send(Ev::Open(o, show));
        }
        Err(e) => send_error(ev, &e),
    }
}

/// Read a Spotify track, album or artist from its embed page and look it up
/// on TIDAL by name.
async fn spotify_fallback(client: &mut TidalClient, link: &Link) -> anyhow::Result<Opened> {
    let embed = crate::import::fetch_embed(&client.http(), link.kind.word(), &link.id).await?;
    match link.kind {
        Kind::Track => {
            let src = embed.tracks.first().ok_or_else(|| anyhow::anyhow!("empty track page"))?;
            let (track, _) = find_on_tidal(client, src).await.ok_or_else(|| anyhow::anyhow!("no match"))?;
            Ok(Opened::Track(Box::new(track)))
        }
        Kind::Album => {
            let results = client.search(&format!("{} {}", embed.name, embed.subtitle)).await?;
            let i = crate::import::best_album(&embed.name, &embed.subtitle, &results.albums)
                .ok_or_else(|| anyhow::anyhow!("no match"))?;
            let album = client.album(results.albums[i].id).await?;
            Ok(Opened::Album(Box::new(album)))
        }
        Kind::Artist => {
            let results = client.search(&embed.name).await?;
            let i = crate::import::best_artist(&embed.name, &results.artists).ok_or_else(|| anyhow::anyhow!("no match"))?;
            let artist = client.artist_info(results.artists[i].id).await?;
            Ok(Opened::Artist(Box::new(artist)))
        }
        Kind::Playlist => Err(anyhow::anyhow!("playlists are imported, not opened")),
    }
}

/// GET a linkhop answer; network errors, 429 and 5xx are retried.
async fn linkhop_get(http: &reqwest::Client, url: &str) -> anyhow::Result<serde_json::Value> {
    let mut last = anyhow::anyhow!("linkhop unreachable");
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(600 * attempt)).await;
        }
        let resp = match http.get(url).timeout(Duration::from_secs(20)).send().await {
            Ok(r) => r,
            Err(e) => {
                last = e.into();
                continue;
            }
        };
        let status = resp.status();
        if status.is_success() {
            match crate::http::json(resp, crate::http::MAX_API).await {
                Ok(v) => return Ok(v),
                Err(e) => {
                    last = e;
                    continue;
                }
            }
        }
        last = anyhow::anyhow!("linkhop answered with {status}");
        if !(status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS) {
            break;
        }
    }
    Err(last)
}

fn urlencode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => { let _ = write!(out, "%{b:02X}"); }
        }
    }
    out
}

/// An artist page: its five parts are asked for at once (each on a copy of the client) and the
/// page is sent when all are there; the finished page is kept on disk for the next visit.
async fn load_artist(client: &mut TidalClient, ev: &Sender<Ev>, id: u64) {
    let warn = |what: &str, e: &anyhow::Error| log::warn!("artist {what} failed: {}", crate::http::describe(e));
    let (mut a, mut b, mut c, mut d) = (client.clone(), client.clone(), client.clone(), client.clone());
    let top = format!("artist:{id}");
    let (artist, top_tracks, albums, eps_and_singles, compilations) = tokio::join!(
        client.artist_info(id),
        a.collection_tracks(&top),
        b.artist_albums(id, "ALBUMS"),
        c.artist_albums(id, "EPSANDSINGLES"),
        d.artist_albums(id, "COMPILATIONS"),
    );
    let mut page = ArtistPage {
        artist: artist.unwrap_or_else(|e| {
            warn("info", &e);
            crate::model::Artist { id, ..Default::default() }
        }),
        ..Default::default()
    };
    let mut complete = true;
    match top_tracks {
        Ok(tracks) => page.top_tracks = tracks,
        Err(e) => {
            warn("top tracks", &e);
            complete = false;
        }
    }
    match albums {
        Ok(list) => page.albums = list,
        Err(e) => {
            warn("albums", &e);
            complete = false;
        }
    }
    match eps_and_singles {
        Ok(list) => {
            let (singles, eps) = list.into_iter().partition(|a| a.kind.as_deref() == Some("SINGLE"));
            page.singles = singles;
            page.eps = eps;
        }
        Err(e) => {
            warn("EPs", &e);
            complete = false;
        }
    }
    match compilations {
        Ok(list) => page.compilations = list,
        Err(e) => {
            warn("compilations", &e);
            complete = false;
        }
    }
    page.done = true;
    // only a whole page replaces the one on disk
    if complete && !page.artist.name.is_empty() {
        crate::cache::write(&format!("artist-{id}"), &page);
    }
    let _ = ev.send(Ev::Artist(Box::new(page)));
}

async fn login(client: &mut TidalClient, ev: &Sender<Ev>) {
    let device = match client.device_authorization().await {
        Ok(d) => d,
        Err(e) => return send_error(ev, &e),
    };
    let _ = ev.send(Ev::DeviceCode {
        user_code: device.user_code.clone(),
        uri: device.verification_uri.clone(),
        uri_complete: device.verification_uri_complete.clone(),
    });

    let mut interval = device.interval.max(1);
    let deadline = Instant::now() + Duration::from_secs(device.expires_in);
    loop {
        if Instant::now() > deadline {
            let _ = ev.send(Ev::Error(
                "Sign-in expired — please try again".into(),
            ));
            return;
        }
        tokio::time::sleep(Duration::from_secs(interval)).await;
        match client.poll_device_token(&device.device_code).await {
            Ok(Poll::Done(tokens)) => {
                let _ = ev.send(Ev::Tokens(*tokens));
                load_user(client, ev).await;
                return;
            }
            Ok(Poll::SlowDown) => interval += 2,
            Ok(Poll::Pending) => {}
            Err(e) => return send_error(ev, &e),
        }
    }
}

/// The session (which sets the account and country of the client) in order with the other
/// commands; the profile, the playlists and the home page then load on their own task, so the
/// commands behind this one do not wait for them.
async fn load_user(client: &mut TidalClient, ev: &Sender<Ev>) {
    match client.session_info().await {
        Ok((user_id, country_code)) => {
            // The session call may have refreshed the token; persist the result.
            let _ = ev.send(Ev::Tokens(client.current_tokens()));
            let (mut client, ev) = (client.clone(), ev.clone());
            tokio::spawn(async move {
                let (user_name, picture) = client.user_profile(user_id).await.unwrap_or_default();
                let _ = ev.send(Ev::LoggedIn { user_id, user_name, picture, country_code });
                let mut home_client = client.clone();
                let (playlists, ()) = tokio::join!(client.user_playlists(user_id), load_home(&mut home_client, &ev));
                match playlists {
                    Ok(playlists) => {
                        crate::cache::write("playlists", &playlists);
                        let _ = ev.send(Ev::Playlists(playlists));
                    }
                    Err(e) => send_error(&ev, &e),
                }
            });
        }
        Err(e) => send_error(ev, &e),
    }
}

/// Report an edit's result and refresh the playlist list either way.
async fn finish_playlist_edit(
    client: &mut TidalClient,
    ev: &Sender<Ev>,
    result: anyhow::Result<()>,
    message: &str,
) {
    match result {
        Ok(()) => {
            let _ = ev.send(Ev::Info(message.to_string()));
        }
        Err(e) => send_error(ev, &e),
    }
    if let Some(id) = client.user_id {
        if let Ok(list) = client.user_playlists(id).await {
            crate::cache::write("playlists", &list);
            let _ = ev.send(Ev::Playlists(list));
        }
    }
}

fn send_tracks(ev: &Sender<Ev>, uuid: String, tracks: Vec<Track>) {
    crate::cache::write(&format!("tracks-{uuid}"), &tracks);
    let _ = ev.send(Ev::PlaylistTracks { uuid, tracks });
}

async fn load_home(client: &mut TidalClient, ev: &Sender<Ev>) {
    match client.home_sections().await {
        Ok(sections) => {
            crate::cache::write("home", &sections);
            let _ = ev.send(Ev::Home(sections));
        }
        Err(e) => log::warn!("home failed: {}", crate::http::describe(&e)),
    }
}

/// Raw bytes of a cover from the disk cache, if present.
pub fn cached_cover(url: &str) -> Option<Vec<u8>> {
    crate::fsx::read_limited(&cache_file(url)?, MAX_IMAGE_BYTES).ok()
}

/// Decode a cover, refusing pictures that would unpack to far more than any cover.
pub fn decode_cover(bytes: &[u8]) -> Option<image::RgbaImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_COVER_SIDE);
    limits.max_image_height = Some(MAX_COVER_SIDE);
    limits.max_alloc = Some(MAX_COVER_ALLOC);
    reader.limits(limits);
    match reader.decode() {
        Ok(img) => Some(img.to_rgba8()),
        Err(e) => {
            log::warn!("cover decode failed: {e}");
            None
        }
    }
}

/// TIDAL's biggest covers are 1280 px (artist pictures 750, videos 1280): room to spare.
const MAX_COVER_SIDE: u32 = 4096;
const MAX_COVER_ALLOC: u64 = 96 * 1024 * 1024;

/// Upper bound for the on-disk cover cache.
const CACHE_LIMIT_BYTES: u64 = 400 * 1024 * 1024;

pub fn cache_dir() -> Option<std::path::PathBuf> {
    dirs::cache_dir().map(|d| d.join("oxytide").join("covers"))
}

/// The part of a picture's address that names the picture: mix covers come with a `token` that
/// changes from one answer to the next, while the picture stays the same.
pub fn picture_key(url: &str) -> &str {
    match url.split_once('?') {
        Some((base, query)) if query.split('&').all(|p| p.starts_with("token=")) => base,
        _ => url,
    }
}

/// Stable file name for a URL (FNV-1a, hex).
fn cache_file(url: &str) -> Option<std::path::PathBuf> {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in picture_key(url).bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    cache_dir().map(|d| d.join(format!("{hash:016x}.img")))
}

/// Keep the cover cache within its bound (call off the async threads).
pub fn prune_cover_cache() {
    if let Some(dir) = cache_dir() {
        crate::fsx::prune_dir(&dir, CACHE_LIMIT_BYTES);
    }
}

/// Covers written since the cache was last pruned.
static COVERS_WRITTEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A cover from the disk cache, or else downloaded (only downloads wait for one of the few
/// download turns: covers on disk never queue behind slow ones).
async fn fetch_image(http: reqwest::Client, url: String, ev: Sender<Ev>, turns: Arc<Semaphore>) {
    let path = cache_file(&url);

    // 1) disk cache
    if let Some(path) = path.clone() {
        let read = path.clone();
        if let Ok(Ok(bytes)) = tokio::task::spawn_blocking(move || crate::fsx::read_limited(&read, MAX_IMAGE_BYTES)).await {
            if decode_and_send(&url, bytes, &ev).await {
                log::trace!("cover from disk");
                return;
            }
            let _ = tokio::fs::remove_file(path).await;
        }
    }

    // 2) network, then store
    let Ok(_turn) = turns.acquire_owned().await else { return };
    let bytes = match http.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => match crate::http::body(resp, crate::http::MAX_IMAGE).await {
            Ok(b) => b,
            Err(_) => return,
        },
        _ => return,
    };
    if decode_and_send(&url, bytes.clone(), &ev).await {
        log::trace!("cover downloaded");
        if let Some(path) = path {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = crate::fsx::write_cache(&path, &bytes);
                // now and then, see that the folder stays within its bound
                if COVERS_WRITTEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 256 == 255 {
                    prune_cover_cache();
                }
            })
            .await;
        }
    }
}

/// Covers are a few hundred kB; anything far bigger is not one.
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

/// Decode on a blocking thread: decoding takes milliseconds of CPU and would stall the few
/// threads that drive all network requests.
async fn decode_and_send(url: &str, bytes: Vec<u8>, ev: &Sender<Ev>) -> bool {
    let (url, ev) = (url.to_string(), ev.clone());
    tokio::task::spawn_blocking(move || send_image(&url, &bytes, &ev)).await.unwrap_or(false)
}

/// Decode and forward an image; false if the bytes are not a usable image.
fn send_image(url: &str, bytes: &[u8], ev: &Sender<Ev>) -> bool {
    let Some(rgba) = decode_cover(bytes) else { return false };
    let (width, height) = rgba.dimensions();
    let _ = ev.send(Ev::Image { url: url.to_string(), width: width as usize, height: height as usize, rgba: rgba.into_raw() });
    true
}

/// The error comes from having no connection (not from TIDAL refusing something).
pub fn is_offline(error: &anyhow::Error) -> bool {
    error.chain().any(|e| e.downcast_ref::<reqwest::Error>().is_some_and(|e| e.is_connect() || e.is_timeout()))
}

fn send_error(ev: &Sender<Ev>, error: &anyhow::Error) {
    log::warn!("network error: {}", crate::http::describe(error));
    if is_offline(error) {
        let _ = ev.send(Ev::Offline);
    }
    if crate::tidal::is_session_expired(error) {
        let _ = ev.send(Ev::SessionExpired);
        return;
    }
    let _ = ev.send(Ev::Error(crate::http::redact(&error.to_string())));
}


#[cfg(test)]
mod picture_tests {
    use super::picture_key;

    #[test]
    fn a_changing_token_keeps_the_same_cache_file() {
        let a = "https://images.tidal.com/0/EIAFGIAF/CAEQCCID?token=db03d6ce";
        let b = "https://images.tidal.com/0/EIAFGIAF/CAEQCCID?token=68a07058";
        assert_eq!(picture_key(a), picture_key(b));
        assert_eq!(picture_key("https://resources.tidal.com/images/a/b/320x320.jpg"), "https://resources.tidal.com/images/a/b/320x320.jpg");
        // other queries may name another picture: kept
        assert_ne!(picture_key("https://x.example/p?size=1"), picture_key("https://x.example/p?size=2"));
    }
}

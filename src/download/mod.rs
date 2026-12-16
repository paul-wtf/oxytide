//! Downloaded songs, for playing without a connection.
//!
//! The user keeps albums, playlists, the liked songs or single songs (`store::Collection`); every
//! song in them is downloaded, two at a time, on a thread of its own, encrypted for this
//! installation and account (`crypto`). The app asks the network side for each song's stream
//! (`next_to_resolve`, `resolved`) and plays saved songs from disk (`local`).

pub mod crypto;
pub mod store;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use crypto::{Key, Writer};
use store::{Collection, Meta, Segments, Store};

use crate::manifest::Source;
use crate::model::{StreamInfo, Track};

/// Songs downloaded at the same time.
const PARALLEL: usize = 2;
/// A song that failed this often in a row is shown as failed and left alone.
const ATTEMPTS: u32 = 3;
/// No song is bigger than this (a 30-minute 24-bit/192 kHz FLAC is about 1 GB).
const MAX_SONG: u64 = 3 << 30;
/// Without a confirmed sign-in for this long, saved songs are not played.
const VERIFY_SECS: u64 = 30 * 24 * 3600;
/// Space is checked after every this many bytes.
const SPACE_STEP: u64 = 1 << 20;

/// A saved song, as the audio engine opens it.
#[derive(Clone, Debug, PartialEq)]
pub struct Local {
    pub path: PathBuf,
    pub track_id: u64,
    pub key: Key,
    pub segments: Option<Segments>,
}

/// Where a song stands.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Saved,
    Queued,
    /// Downloading, with how far it is (0–1).
    Loading(f32),
    Failed(String),
}

struct Job {
    track: Track,
    info: StreamInfo,
    path: PathBuf,
    key: Key,
    user_id: u64,
    dir: PathBuf,
    /// Bytes the downloads may still take, and the free space to leave.
    room: Option<u64>,
    min_free: u64,
    cancel: Arc<AtomicBool>,
}

enum Done {
    Progress { track_id: u64, fraction: f32 },
    Saved(Box<Meta>),
    Failed { track_id: u64, message: String },
    NoSpace { track_id: u64 },
    Stopped { track_id: u64 },
}

pub struct Downloads {
    store: Store,
    install_key: Option<[u8; 32]>,
    user_id: Option<u64>,
    key: Option<Key>,
    state: store::State,
    metas: HashMap<u64, Meta>,
    collections: Vec<Collection>,
    /// Every wanted song, by id.
    wanted: HashMap<u64, Track>,
    queue: VecDeque<u64>,
    resolving: HashSet<u64>,
    active: HashMap<u64, (f32, Arc<AtomicBool>)>,
    failed: HashMap<u64, (u32, String)>,
    pub paused: bool,
    /// The last download stopped for lack of space; nothing more starts until limits change.
    pub no_space: bool,
    limit: u64,
    min_free: u64,
    pub quality: String,
    used: u64,
    jobs: Option<tokio::sync::mpsc::Sender<Job>>,
    done_tx: Sender<Done>,
    done: Receiver<Done>,
}

impl Downloads {
    pub fn new(dir: Option<PathBuf>) -> Self {
        let dir = dir.or_else(|| dirs::data_dir().map(|d| d.join("oxytide").join("downloads"))).unwrap_or_else(|| PathBuf::from("oxytide-downloads"));
        let (done_tx, done) = mpsc::channel();
        Self {
            store: Store::new(dir),
            install_key: None,
            user_id: None,
            key: None,
            state: store::State::default(),
            metas: HashMap::new(),
            collections: Vec::new(),
            wanted: HashMap::new(),
            queue: VecDeque::new(),
            resolving: HashSet::new(),
            active: HashMap::new(),
            failed: HashMap::new(),
            paused: false,
            no_space: false,
            limit: 0,
            min_free: 0,
            quality: "HI_RES_LOSSLESS".into(),
            used: 0,
            jobs: None,
            done_tx,
            done,
        }
    }

    pub fn signed_in(&self) -> bool {
        self.user_id.is_some()
    }

    pub fn dir(&self) -> &std::path::Path {
        self.store.dir()
    }

    pub fn set_limits(&mut self, limit_gb: f32, min_free_gb: f32) {
        self.limit = gb(limit_gb);
        self.min_free = gb(min_free_gb);
        self.no_space = false;
    }

    /// The signed-in account: its saved songs become playable.
    pub fn sign_in(&mut self, user_id: u64) {
        if self.user_id == Some(user_id) {
            return;
        }
        self.stop_all();
        if self.install_key.is_none() {
            self.install_key = install_key();
        }
        let Some(install) = self.install_key else {
            log::warn!("no installation key: downloads are off");
            return;
        };
        self.user_id = Some(user_id);
        self.key = Some(Key::derive(&install, user_id));
        self.state = self.store.state();
        if self.state.user_id != Some(user_id) {
            // another account's songs stay on disk, unreadable and unlisted, until it is back
            self.state = store::State { user_id: Some(user_id), verified_at: 0 };
        }
        self.metas = self.store.metas(user_id);
        self.collections = self.store.collections();
        self.plan();
        self.used = self.store.size();
    }

    /// TIDAL confirmed the sign-in just now.
    pub fn verified(&mut self) {
        if self.user_id.is_some() {
            self.state.verified_at = now();
            self.store.save_state(&self.state);
        }
    }

    /// The account was not confirmed for 30 days: saved songs are not played.
    pub fn locked(&self) -> bool {
        self.user_id.is_none() || now().saturating_sub(self.state.verified_at) > VERIFY_SECS
    }

    pub fn sign_out(&mut self, delete: bool) {
        self.stop_all();
        if delete {
            self.store.clear();
        }
        *self = Self { store: Store::new(self.store.dir().to_path_buf()), paused: self.paused, limit: self.limit, min_free: self.min_free, quality: std::mem::take(&mut self.quality), ..Self::new(None) };
    }

    pub fn status(&self, track_id: u64) -> Option<Status> {
        if self.metas.contains_key(&track_id) {
            return Some(Status::Saved);
        }
        if let Some((fraction, _)) = self.active.get(&track_id) {
            return Some(Status::Loading(*fraction));
        }
        if let Some((n, message)) = self.failed.get(&track_id) {
            if *n >= ATTEMPTS {
                return Some(Status::Failed(message.clone()));
            }
        }
        self.wanted.contains_key(&track_id).then_some(Status::Queued)
    }

    pub fn is_saved(&self, track_id: u64) -> bool {
        self.metas.contains_key(&track_id)
    }

    /// Saved and playable now.
    pub fn playable(&self, track_id: u64) -> bool {
        !self.locked() && self.is_saved(track_id)
    }

    pub fn collections(&self) -> &[Collection] {
        &self.collections
    }

    pub fn collection(&self, kind: &str, id: &str) -> Option<&Collection> {
        self.collections.iter().find(|c| c.kind == kind && c.id == id)
    }

    /// Songs of a kept collection that are saved, and how many it has.
    pub fn progress(&self, kind: &str, id: &str) -> Option<(usize, usize)> {
        let c = self.collection(kind, id)?;
        Some((c.tracks.iter().filter(|t| self.is_saved(t.id)).count(), c.tracks.len()))
    }

    /// Keep a collection (or, for kind `tracks`, add songs to the single songs kept).
    pub fn keep(&mut self, mut c: Collection) {
        if self.user_id.is_none() {
            return;
        }
        if let Some(old) = self.collections.iter_mut().find(|o| o.kind == c.kind && o.id == c.id) {
            if c.kind == "tracks" {
                let have: HashSet<u64> = old.tracks.iter().map(|t| t.id).collect();
                old.tracks.extend(c.tracks.into_iter().filter(|t| !have.contains(&t.id)));
            } else {
                *old = c;
            }
            self.store.save_collection(old);
        } else {
            c.tracks.retain(|t| t.id != 0);
            self.store.save_collection(&c);
            self.collections.push(c);
        }
        self.no_space = false;
        self.plan();
    }

    /// The list of a kept collection was loaded again: follow its changes.
    pub fn sync(&mut self, kind: &str, id: &str, tracks: &[Track]) {
        let Some(c) = self.collections.iter_mut().find(|c| c.kind == kind && c.id == id) else { return };
        if c.tracks.iter().map(|t| t.id).eq(tracks.iter().map(|t| t.id)) {
            return;
        }
        c.tracks = tracks.to_vec();
        self.store.save_collection(c);
        self.plan();
    }

    /// Stop keeping a collection; its songs go unless another one keeps them.
    pub fn forget(&mut self, kind: &str, id: &str) {
        self.collections.retain(|c| !(c.kind == kind && c.id == id));
        self.store.remove_collection(&store::key(kind, id));
        self.plan();
    }

    /// Remove one song from the single songs kept. Returns whether it stays (an album or
    /// playlist that is kept holds it).
    pub fn forget_track(&mut self, track_id: u64) -> bool {
        if let Some(c) = self.collections.iter_mut().find(|c| c.kind == "tracks") {
            c.tracks.retain(|t| t.id != track_id);
            let c = c.clone();
            self.store.save_collection(&c);
        }
        self.plan();
        self.wanted.contains_key(&track_id)
    }

    /// Move the downloads to another folder (within one disk, a rename; across disks, copied).
    pub fn move_to(&mut self, dir: PathBuf) -> std::io::Result<()> {
        if dir == self.store.dir() {
            return Ok(());
        }
        self.stop_all();
        crate::fsx::create_private_dir(&dir)?;
        let old = self.store.dir().to_path_buf();
        for name in ["t", "m", "collections", "state.json"] {
            let (from, to) = (old.join(name), dir.join(name));
            if !from.exists() {
                continue;
            }
            if to.exists() {
                return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already holds downloads", dir.display())));
            }
            if std::fs::rename(&from, &to).is_err() {
                copy_tree(&from, &to)?;
                if from.is_dir() {
                    std::fs::remove_dir_all(&from)?;
                } else {
                    std::fs::remove_file(&from)?;
                }
            }
        }
        self.store = Store::new(dir);
        if let Some(user_id) = self.user_id.take() {
            self.sign_in(user_id);
        }
        Ok(())
    }

    /// Delete every download.
    pub fn clear(&mut self) {
        self.stop_all();
        self.store.clear();
        self.metas.clear();
        self.collections.clear();
        self.failed.clear();
        self.plan();
        self.used = self.store.size();
    }

    /// Bytes the downloads take.
    pub fn used(&self) -> u64 {
        self.used
    }

    /// Songs waiting, and the one downloading furthest along.
    pub fn pending(&self) -> usize {
        self.queue.len() + self.resolving.len() + self.active.len()
    }

    /// Work out what is wanted, what is still to fetch, and delete what nobody wants.
    fn plan(&mut self) {
        self.wanted = self.collections.iter().flat_map(|c| c.tracks.iter()).map(|t| (t.id, t.clone())).collect();
        let wanted: HashSet<u64> = self.wanted.keys().copied().collect();
        for (id, (_, cancel)) in &self.active {
            if !wanted.contains(id) {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        if self.user_id.is_some() {
            let keep: HashSet<u64> = wanted.iter().copied().chain(self.active.keys().copied()).collect();
            // songs of another account are kept too: they belong to it
            let mine: HashSet<u64> = self.metas.keys().copied().collect();
            self.metas.retain(|id, _| keep.contains(id));
            let gone: HashSet<u64> = mine.difference(&keep).copied().collect();
            for id in gone {
                self.store.remove(id);
            }
            self.used = self.store.size().max(self.metas.values().map(|m| m.len).sum());
        }
        let mut seen = HashSet::new();
        self.queue = self
            .collections
            .iter()
            .flat_map(|c| c.tracks.iter().map(|t| t.id))
            .filter(|id| seen.insert(*id))
            .filter(|id| !self.metas.contains_key(id) && !self.active.contains_key(id) && !self.resolving.contains(id))
            .collect();
    }

    /// The next song whose stream the network side should look up (in `self.quality`).
    pub fn next_to_resolve(&mut self) -> Option<u64> {
        if self.paused || self.no_space || self.locked() || self.resolving.len() + self.active.len() >= PARALLEL {
            return None;
        }
        while let Some(id) = self.queue.pop_front() {
            if self.metas.contains_key(&id) || !self.wanted.contains_key(&id) || self.failed.get(&id).is_some_and(|(n, _)| *n >= ATTEMPTS) {
                continue;
            }
            self.resolving.insert(id);
            return Some(id);
        }
        None
    }

    /// The network side answered a lookup.
    pub fn resolved(&mut self, track_id: u64, info: Result<StreamInfo, String>) {
        if !self.resolving.remove(&track_id) {
            return;
        }
        let (Some(track), Some(key), Some(user_id)) = (self.wanted.get(&track_id).cloned(), self.key.clone(), self.user_id) else { return };
        let info = match info {
            Ok(info) => info,
            Err(message) => {
                self.fail(track_id, message);
                return;
            }
        };
        let Some(jobs) = self.jobs() else { return };
        let cancel = Arc::new(AtomicBool::new(false));
        let room = (self.limit > 0).then(|| self.limit.saturating_sub(self.used));
        let job = Job { track, info, path: self.store.audio(track_id), key, user_id, dir: self.store.dir().to_path_buf(), room, min_free: self.min_free, cancel: cancel.clone() };
        if jobs.try_send(job).is_ok() {
            self.active.insert(track_id, (0.0, cancel));
        } else {
            self.queue.push_back(track_id);
        }
    }

    fn fail(&mut self, track_id: u64, message: String) {
        let entry = self.failed.entry(track_id).or_insert((0, String::new()));
        entry.0 += 1;
        entry.1 = message;
        if entry.0 < ATTEMPTS {
            self.queue.push_back(track_id);
        }
    }

    /// Take the worker's news; true if anything changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(done) = self.done.try_recv() {
            changed = true;
            match done {
                Done::Progress { track_id, fraction } => {
                    if let Some(entry) = self.active.get_mut(&track_id) {
                        entry.0 = fraction;
                    }
                }
                Done::Saved(meta) => {
                    let id = meta.track.id;
                    self.active.remove(&id);
                    self.failed.remove(&id);
                    if self.wanted.contains_key(&id) {
                        self.metas.insert(id, *meta);
                    } else {
                        self.store.remove(id);
                    }
                    self.used = self.store.size();
                }
                Done::Failed { track_id, message } => {
                    self.active.remove(&track_id);
                    log::warn!("download of {track_id} failed: {message}");
                    self.fail(track_id, message);
                }
                Done::NoSpace { track_id } => {
                    self.active.remove(&track_id);
                    self.no_space = true;
                    self.queue.push_front(track_id);
                }
                Done::Stopped { track_id } => {
                    self.active.remove(&track_id);
                    if !self.wanted.contains_key(&track_id) {
                        self.store.remove(track_id);
                    } else if !self.queue.contains(&track_id) {
                        self.queue.push_front(track_id);
                    }
                }
            }
        }
        changed
    }

    /// Stop every running download (they go on from where they were later).
    pub fn stop_all(&mut self) {
        for (_, cancel) in self.active.values() {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Screenshots of the demo: show songs as saved or loading without downloading them.
    #[cfg(debug_assertions)]
    pub fn demo(&mut self, saved: &[Track], loading: &[(u64, f32)]) {
        self.user_id.get_or_insert(1);
        self.state.verified_at = now();
        for t in saved {
            let meta = Meta { track: t.clone(), user_id: 1, quality: "LOSSLESS".into(), codec: None, bit_depth: None, sample_rate: None, replay_gain: None, peak: None, album_replay_gain: None, album_peak: None, len: 40 << 20, sha256: String::new(), segments: None, saved_at: 0 };
            self.metas.insert(t.id, meta);
        }
        for (id, f) in loading {
            self.active.insert(*id, (*f, Arc::new(AtomicBool::new(false))));
        }
        self.used += saved.len() as u64 * (40 << 20);
        self.paused = true;
    }

    /// How to play a saved song: as a stream from disk.
    pub fn local(&self, track_id: u64) -> Option<StreamInfo> {
        if self.locked() {
            return None;
        }
        let meta = self.metas.get(&track_id)?;
        let local = Local { path: self.store.audio(track_id), track_id, key: self.key.clone()?, segments: meta.segments.clone() };
        Some(StreamInfo {
            source: Source::Local(local),
            codec: meta.codec.clone(),
            audio_quality: Some(meta.quality.clone()),
            bit_depth: meta.bit_depth,
            sample_rate: meta.sample_rate,
            replay_gain: meta.replay_gain,
            peak: meta.peak,
            album_replay_gain: meta.album_replay_gain,
            album_peak: meta.album_peak,
        })
    }

    /// A saved song could not be read: it is fetched again.
    pub fn damaged(&mut self, track_id: u64) {
        if self.metas.remove(&track_id).is_some() {
            log::warn!("the download of {track_id} is damaged; it is downloaded again");
            self.store.remove(track_id);
            self.queue.push_front(track_id);
        }
    }

    fn jobs(&mut self) -> Option<tokio::sync::mpsc::Sender<Job>> {
        if self.jobs.as_ref().is_none_or(tokio::sync::mpsc::Sender::is_closed) {
            let (tx, rx) = tokio::sync::mpsc::channel(PARALLEL * 2);
            let done = self.done_tx.clone();
            let spawned = std::thread::Builder::new().name("oxytide-download".into()).spawn(move || worker(rx, &done));
            if let Err(e) = spawned {
                log::error!("no download thread: {e}");
                return None;
            }
            self.jobs = Some(tx);
        }
        self.jobs.clone()
    }
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    if from.is_file() {
        std::fs::copy(from, to)?;
        return Ok(());
    }
    crate::fsx::create_private_dir(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        copy_tree(&entry.path(), &to.join(entry.file_name()))?;
    }
    Ok(())
}

fn gb(v: f32) -> u64 {
    (f64::from(v.max(0.0)) * f64::from(1u32 << 30)) as u64
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// This installation's key (`cache.key` next to the settings), made on first use.
fn install_key() -> Option<[u8; 32]> {
    let path = dirs::config_dir()?.join("oxytide").join("cache.key");
    if let Ok(bytes) = crate::fsx::read_limited(&path, 64) {
        if let Ok(key) = <[u8; 32]>::try_from(bytes.as_slice()) {
            return Some(key);
        }
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).ok()?;
    crate::fsx::write_private(&path, &key).ok()?;
    Some(key)
}

/// The download thread: runs the jobs, two at a time (the app sends no more), until the app's
/// handle is gone.
fn worker(mut jobs: tokio::sync::mpsc::Receiver<Job>, done: &Sender<Done>) {
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            log::error!("no download runtime: {e}");
            return;
        }
    };
    let http = match crate::http::client(Duration::from_hours(1)) {
        Ok(c) => c,
        Err(e) => {
            log::error!("no HTTP client for downloads: {e}");
            return;
        }
    };
    rt.block_on(async {
        let mut running = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                job = jobs.recv() => {
                    let Some(job) = job else { break };
                    let (http, done) = (http.clone(), done.clone());
                    running.spawn(async move {
                        let id = job.track.id;
                        let cancel = job.cancel.clone();
                        let result = fetch(&http, job, &done).await;
                        let _ = done.send(match result {
                            Ok(meta) => Done::Saved(Box::new(meta)),
                            Err(Fail::Stopped) => Done::Stopped { track_id: id },
                            Err(Fail::NoSpace) => Done::NoSpace { track_id: id },
                            Err(Fail::Error(_)) if cancel.load(Ordering::Relaxed) => Done::Stopped { track_id: id },
                            Err(Fail::Error(message)) => Done::Failed { track_id: id, message },
                        });
                        crate::wake::wake();
                    });
                }
                Some(_) = running.join_next(), if !running.is_empty() => {}
            }
        }
        // the app is closing: running downloads stop where they are and go on next time
        running.shutdown().await;
    });
}

enum Fail {
    Stopped,
    NoSpace,
    Error(String),
}

impl<E: std::fmt::Display> From<E> for Fail {
    fn from(e: E) -> Self {
        Fail::Error(crate::http::redact(&e.to_string()))
    }
}

/// Download one song into its encrypted file.
async fn fetch(http: &reqwest::Client, job: Job, done: &Sender<Done>) -> Result<Meta, Fail> {
    let id = job.track.id;
    let mut space = Space { job: &job, next_check: 0, start: 0 };
    let segments = match &job.info.source {
        Source::File(url) => {
            crate::manifest::check_url(url)?;
            let mut writer = Writer::open(&job.path, &job.key, id)?;
            let from = writer.written();
            space.start = from;
            let resp = http.get(url).header(reqwest::header::RANGE, format!("bytes={from}-")).send().await?;
            let resp = resp.error_for_status()?;
            if from > 0 && resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
                // the server sends it all again: begin again
                drop(writer);
                let _ = std::fs::remove_file(crypto::part_path(&job.path));
                writer = Writer::open(&job.path, &job.key, id)?;
            }
            let total = resp.content_length().map(|n| n + writer.len());
            copy(resp, &mut writer, &job, &mut space, |got| {
                let fraction = total.map_or(0.0, |t| got as f32 / t.max(1) as f32);
                let _ = done.send(Done::Progress { track_id: id, fraction });
            })
            .await?;
            finish(writer, &job, None)
        }
        Source::Segments { init, media, starts } => {
            // segments do not line up with the chunks: a broken-off download begins again
            let _ = std::fs::remove_file(crypto::part_path(&job.path));
            let mut writer = Writer::open(&job.path, &job.key, id)?;
            let mut offsets = Vec::with_capacity(media.len());
            let mut init_len = 0;
            let n = media.len() + 1;
            for (i, url) in std::iter::once(init).chain(media.iter()).enumerate() {
                crate::manifest::check_url(url)?;
                if i > 0 {
                    offsets.push(writer.len());
                }
                let resp = http.get(url).send().await?.error_for_status()?;
                copy(resp, &mut writer, &job, &mut space, |_| {}).await?;
                if i == 0 {
                    init_len = writer.len();
                }
                let _ = done.send(Done::Progress { track_id: id, fraction: (i + 1) as f32 / n as f32 });
                crate::wake::wake();
            }
            finish(writer, &job, Some(Segments { init_len, offsets, starts: starts.clone() }))
        }
        Source::Local(_) => Err(Fail::Error("already saved".into())),
    }?;
    Ok(segments)
}

fn finish(writer: Writer, job: &Job, segments: Option<Segments>) -> Result<Meta, Fail> {
    let (len, sha256) = writer.finish()?;
    let meta = Meta {
        track: job.track.clone(),
        user_id: job.user_id,
        quality: job.info.audio_quality.clone().unwrap_or_default(),
        codec: job.info.codec.clone(),
        bit_depth: job.info.bit_depth,
        sample_rate: job.info.sample_rate,
        replay_gain: job.info.replay_gain,
        peak: job.info.peak,
        album_replay_gain: job.info.album_replay_gain,
        album_peak: job.info.album_peak,
        len,
        sha256,
        segments,
        saved_at: now(),
    };
    Store::new(job.dir.clone()).save_meta(&meta);
    Ok(meta)
}

/// Checks the space as a download grows.
struct Space<'a> {
    job: &'a Job,
    next_check: u64,
    /// Bytes that were there already when this run began (they count against nothing new).
    start: u64,
}

impl Space<'_> {
    fn check(&mut self, written: u64) -> Result<(), Fail> {
        if written < self.next_check {
            return Ok(());
        }
        self.next_check = written + SPACE_STEP;
        if written > MAX_SONG {
            return Err(Fail::Error("the song is too large".into()));
        }
        if self.job.room.is_some_and(|room| written.saturating_sub(self.start) > room) {
            return Err(Fail::NoSpace);
        }
        if store::free_space(&self.job.dir).is_some_and(|free| free < self.job.min_free + SPACE_STEP) {
            return Err(Fail::NoSpace);
        }
        Ok(())
    }
}

async fn copy(mut resp: reqwest::Response, writer: &mut Writer, job: &Job, space: &mut Space<'_>, progress: impl Fn(u64)) -> Result<(), Fail> {
    let mut reported = 0;
    loop {
        if job.cancel.load(Ordering::Relaxed) {
            return Err(Fail::Stopped);
        }
        let chunk = match tokio::time::timeout(Duration::from_secs(30), resp.chunk()).await {
            Ok(chunk) => chunk?,
            Err(_) => return Err(Fail::Error("the download stalled".into())),
        };
        let Some(chunk) = chunk else { return Ok(()) };
        space.check(writer.len() + chunk.len() as u64)?;
        writer.write(&chunk)?;
        if writer.len() >= reported + (512 << 10) {
            reported = writer.len();
            progress(reported);
            crate::wake::wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn songs_are_queued_once_and_only_while_wanted() {
        let dir = std::env::temp_dir().join(format!("oxytide-dl-{}", std::process::id()));
        let mut d = Downloads::new(Some(dir.clone()));
        d.install_key = Some([5; 32]);
        d.sign_in(1);
        d.verified();
        let t = |id: u64| Track { id, title: format!("t{id}"), ..Default::default() };
        d.keep(Collection { kind: "album".into(), id: "a".into(), title: "A".into(), cover: None, tracks: vec![t(1), t(2), t(3)] });
        d.keep(Collection { kind: "tracks".into(), id: "single".into(), title: String::new(), cover: None, tracks: vec![t(3), t(4)] });
        assert_eq!(d.queue, [1, 2, 3, 4]);
        assert_eq!(d.status(2), Some(Status::Queued));
        assert_eq!(d.progress("album", "a"), Some((0, 3)));

        // two at a time
        assert_eq!(d.next_to_resolve(), Some(1));
        assert_eq!(d.next_to_resolve(), Some(2));
        assert_eq!(d.next_to_resolve(), None);
        d.resolved(1, Err("nope".into()));
        assert_eq!(d.next_to_resolve(), Some(3));

        // a song both lists keep stays when one lets it go
        d.forget("album", "a");
        assert!(!d.forget_track(4));
        assert_eq!(d.status(3), Some(Status::Queued));
        assert_eq!(d.status(1), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_kept_song_is_downloaded_encrypted_and_plays_from_disk() {
        let dir = std::env::temp_dir().join(format!("oxytide-dl-e2e-{}", std::process::id()));
        let wav = crate::audio::test_wav(48_000, 3.0);
        let (url, _) = crate::audio::test_server(Arc::new(wav.clone()), true);
        let mut d = Downloads::new(Some(dir.clone()));
        d.install_key = Some([6; 32]);
        d.sign_in(9);
        d.verified();
        let track = Track { id: 77, title: "x".into(), duration: 3, ..Default::default() };
        d.keep(Collection { kind: "tracks".into(), id: "tracks".into(), title: String::new(), cover: None, tracks: vec![track] });
        assert_eq!(d.next_to_resolve(), Some(77));
        let info = StreamInfo { source: Source::File(url.clone()), codec: None, audio_quality: Some("LOSSLESS".into()), ..Default::default() };
        d.resolved(77, Ok(info));
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while d.status(77) != Some(Status::Saved) {
            assert!(std::time::Instant::now() < deadline, "not saved: {:?} {:?}", d.status(77), d.failed);
            d.poll();
            std::thread::sleep(Duration::from_millis(20));
        }
        // nothing of the audio is readable as it is on disk
        let raw = std::fs::read(d.store.audio(77)).unwrap();
        assert!(raw.windows(4).all(|w| w != b"RIFF"));

        let local = d.local(77).unwrap();
        let (_, from_disk) = crate::audio::decode_some(local.source.clone(), None, 0.0, 48_000, 1_000_000).unwrap();
        let (_, streamed) = crate::audio::decode_some(Source::File(url), None, 0.0, 48_000, 1_000_000).unwrap();
        assert_eq!(from_disk.len(), 2 * 144_000);
        assert_eq!(from_disk, streamed);
        let (ready, _) = crate::audio::decode_some(local.source.clone(), None, 2.0, 48_000, 100).unwrap();
        assert!((ready.start - 2.0).abs() < 0.01);

        // a damaged file does not play, and the song is fetched again
        let mut bad = raw;
        let n = bad.len() / 2;
        bad[n] ^= 0x40;
        std::fs::write(d.store.audio(77), bad).unwrap();
        assert!(crate::audio::decode_some(local.source, None, 0.0, 48_000, 1_000_000).is_err());
        d.damaged(77);
        assert_eq!(d.status(77), Some(Status::Queued));

        // after 30 days without a confirmed sign-in, saved songs do not play
        d.state.verified_at = now() - VERIFY_SECS - 1;
        assert!(d.locked() && d.local(77).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Downloads a song from TIDAL as DASH segments and as one file, and plays both from disk:
    /// `cargo test live_download -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a TIDAL sign-in"]
    fn live_download() {
        let cfg = crate::config::Settings::load();
        let tokens = crate::tidal::Tokens {
            access_token: cfg.access_token.clone(),
            refresh_token: cfg.refresh_token.clone(),
            expires_in: 0,
            token_type: "Bearer".into(),
            user_id: cfg.user_id,
        };
        let dir = std::env::temp_dir().join(format!("oxytide-dl-live-{}", std::process::id()));
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut client = crate::tidal::TidalClient::new(cfg.country_code.clone()).unwrap();
        client.set_tokens(&tokens);
        for (n, quality) in ["HI_RES_LOSSLESS", "LOSSLESS"].into_iter().enumerate() {
            let info = rt.block_on(client.download_info(77_705_177, quality)).unwrap();
            let kind = if matches!(info.source, Source::Segments { .. }) { "segments" } else { "file" };
            let mut d = Downloads::new(Some(dir.join(quality)));
            d.install_key = Some([7; 32]);
            d.sign_in(1);
            d.verified();
            let track = Track { id: 77_705_177, duration: 251, ..Default::default() };
            d.keep(Collection { kind: "tracks".into(), id: "tracks".into(), title: String::new(), cover: None, tracks: vec![track] });
            assert_eq!(d.next_to_resolve(), Some(77_705_177));
            let t = std::time::Instant::now();
            d.resolved(77_705_177, Ok(info));
            while d.status(77_705_177) != Some(Status::Saved) {
                assert!(t.elapsed() < Duration::from_secs(300), "{:?} {:?}", d.status(77_705_177), d.failed);
                d.poll();
                std::thread::sleep(Duration::from_millis(50));
            }
            let size = std::fs::metadata(d.store.audio(77_705_177)).unwrap().len();
            println!("{quality} ({kind}): {size} bytes in {:?}", t.elapsed());
            let local = d.local(77_705_177).unwrap();
            let (ready, pcm) = crate::audio::decode_some(local.source.clone(), local.codec.clone(), 0.0, 48_000, 48_000).unwrap();
            assert_eq!(pcm.len(), 96_000);
            let (seeked, _) = crate::audio::decode_some(local.source.clone(), local.codec.clone(), 120.0, 48_000, 4800).unwrap();
            println!("  plays: {:.1} s long, seek to {:.2} s", ready.duration, seeked.start);
            assert!((seeked.start - 120.0).abs() < 0.1);
            let _ = n;
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

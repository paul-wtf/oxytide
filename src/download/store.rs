//! The download folder: what is saved, for which account, and what is wanted.
//!
//! ```text
//! <dir>/t/<track id>.oxa          the audio (see `crypto`), .part while it downloads
//! <dir>/m/<track id>.json         what the song is and how it was saved
//! <dir>/collections/<kind>-<id>.json   albums, playlists, liked songs and single songs to keep
//! <dir>/state.json                the account and when it was last confirmed
//! ```
//!
//! There is no separate index: which songs are wanted is the union of the collections, and which
//! are saved is the metadata files with their audio next to them. So the two cannot disagree.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::Track;

/// Largest metadata or collection file read.
const MAX_JSON: u64 = 16 * 1024 * 1024;

/// How a saved song was stored, and what it is.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Meta {
    pub track: Track,
    pub user_id: u64,
    pub quality: String,
    pub codec: Option<String>,
    pub bit_depth: Option<u32>,
    pub sample_rate: Option<u32>,
    pub replay_gain: Option<f32>,
    pub peak: Option<f32>,
    /// The album's `ReplayGain` and peak (songs saved before 1.1 do not have them).
    #[serde(default)]
    pub album_replay_gain: Option<f32>,
    #[serde(default)]
    pub album_peak: Option<f32>,
    /// Length and SHA-256 of the audio.
    pub len: u64,
    pub sha256: String,
    /// For songs saved from DASH segments: where each one begins (for seeking).
    #[serde(default)]
    pub segments: Option<Segments>,
    /// When it was saved (seconds since 1970).
    pub saved_at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Segments {
    /// Bytes of the initialisation segment at the start.
    pub init_len: u64,
    /// Where each media segment starts in the audio, and when in the song.
    pub offsets: Vec<u64>,
    pub starts: Vec<f64>,
}

/// Songs the user wants to keep: an album, a playlist, the liked songs, or single songs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Collection {
    /// `album`, `playlist`, `liked` or `tracks`.
    pub kind: String,
    pub id: String,
    pub title: String,
    pub cover: Option<String>,
    pub tracks: Vec<Track>,
}

impl Collection {
    pub fn key(&self) -> String {
        key(&self.kind, &self.id)
    }
}

pub fn key(kind: &str, id: &str) -> String {
    format!("{kind}-{id}")
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub user_id: Option<u64>,
    /// When the account was last confirmed by TIDAL (seconds since 1970).
    pub verified_at: u64,
}

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn audio(&self, track_id: u64) -> PathBuf {
        self.dir.join("t").join(format!("{track_id}.oxa"))
    }

    fn meta_path(&self, track_id: u64) -> PathBuf {
        self.dir.join("m").join(format!("{track_id}.json"))
    }

    fn collection_path(&self, key: &str) -> PathBuf {
        self.dir.join("collections").join(format!("{key}.json"))
    }

    pub fn state(&self) -> State {
        read_json(&self.dir.join("state.json")).unwrap_or_default()
    }

    pub fn save_state(&self, state: &State) {
        write_json(&self.dir.join("state.json"), state);
    }

    /// The saved songs of `user_id` whose audio is there.
    pub fn metas(&self, user_id: u64) -> HashMap<u64, Meta> {
        let mut out = HashMap::new();
        for path in json_files(&self.dir.join("m")) {
            let Some(meta) = read_json::<Meta>(&path) else { continue };
            if meta.user_id == user_id && self.audio(meta.track.id).is_file() {
                out.insert(meta.track.id, meta);
            }
        }
        out
    }

    pub fn save_meta(&self, meta: &Meta) {
        write_json(&self.meta_path(meta.track.id), meta);
    }

    pub fn collections(&self) -> Vec<Collection> {
        let mut out: Vec<Collection> = json_files(&self.dir.join("collections")).iter().filter_map(|p| read_json(p)).collect();
        out.sort_by_key(|c| c.title.to_lowercase());
        out
    }

    pub fn save_collection(&self, c: &Collection) {
        write_json(&self.collection_path(&c.key()), c);
    }

    pub fn remove_collection(&self, key: &str) {
        let _ = std::fs::remove_file(self.collection_path(key));
    }

    /// Delete a saved song (audio, unfinished audio and metadata).
    pub fn remove(&self, track_id: u64) {
        let audio = self.audio(track_id);
        let _ = std::fs::remove_file(super::crypto::part_path(&audio));
        let _ = std::fs::remove_file(&audio);
        let _ = std::fs::remove_file(self.meta_path(track_id));
    }

    /// Bytes the download folder takes.
    pub fn size(&self) -> u64 {
        ["t", "m", "collections"].iter().map(|d| folder_size(&self.dir.join(d))).sum()
    }

    /// Delete every download (the folder stays).
    pub fn clear(&self) {
        for d in ["t", "m", "collections"] {
            let _ = std::fs::remove_dir_all(self.dir.join(d));
        }
        let _ = std::fs::remove_file(self.dir.join("state.json"));
    }
}

fn folder_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir).map_or(0, |entries| entries.flatten().filter_map(|e| e.metadata().ok()).filter(std::fs::Metadata::is_file).map(|m| m.len()).sum())
}

fn json_files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).map_or_else(|_| Vec::new(), |entries| entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = crate::fsx::read_limited(path, MAX_JSON).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_json<T: Serialize>(path: &Path, value: &T) {
    match serde_json::to_vec(value) {
        Ok(bytes) => {
            if let Err(e) = crate::fsx::write_private(path, &bytes) {
                log::warn!("could not save {}: {e}", path.display());
            }
        }
        Err(e) => log::warn!("could not save {}: {e}", path.display()),
    }
}

/// Free space on the disk that holds `dir`, in bytes.
#[cfg(unix)]
pub fn free_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is a valid C string and `stat` is a buffer of the right type for the call to fill.
    let ok = unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } == 0;
    if !ok {
        return None;
    }
    // SAFETY: statvfs returned 0, so it filled `stat`.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast, reason = "the field types differ between platforms")]
    Some(stat.f_bavail as u64 * stat.f_frsize as u64)
}

#[cfg(windows)]
pub fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    // SAFETY: `wide` is a NUL-terminated path and `free` a valid place for the answer; the other
    // outputs are optional and left out.
    let ok = unsafe { windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(wide.as_ptr(), &raw mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_saved_songs_of_the_account_count_and_unwanted_ones_go() {
        let dir = std::env::temp_dir().join(format!("oxytide-store-{}", std::process::id()));
        let store = Store::new(dir.clone());
        let meta = |id: u64, user_id: u64| Meta {
            track: Track { id, title: format!("t{id}"), ..Default::default() },
            user_id,
            quality: "LOSSLESS".into(),
            codec: None,
            bit_depth: None,
            sample_rate: None,
            replay_gain: None,
            peak: None,
            album_replay_gain: None,
            album_peak: None,
            len: 1,
            sha256: String::new(),
            segments: None,
            saved_at: 0,
        };
        for (id, user) in [(1, 7), (2, 7), (3, 8)] {
            store.save_meta(&meta(id, user));
            crate::fsx::write_private(&store.audio(id), b"x").unwrap();
        }
        // metadata without its audio is not a download
        store.save_meta(&meta(4, 7));
        let mut ids: Vec<u64> = store.metas(7).into_keys().collect();
        ids.sort_unstable();
        assert_eq!(ids, [1, 2]);

        store.remove(1);
        assert_eq!(store.metas(7).into_keys().collect::<Vec<_>>(), [2]);
        assert_eq!(store.metas(8).len(), 1);

        let c = Collection { kind: "album".into(), id: "5".into(), title: "B".into(), cover: None, tracks: vec![] };
        store.save_collection(&c);
        assert_eq!(store.collections().len(), 1);
        store.remove_collection(&c.key());
        assert!(store.collections().is_empty());
        assert!(store.size() > 0);
        store.clear();
        assert_eq!(store.size(), 0);
        if let Some(free) = free_space(&std::env::temp_dir()) {
            assert!(free > 0);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

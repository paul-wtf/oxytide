//! Data model shared between the TIDAL API client, the network worker and the UI.

use serde::{Deserialize, Serialize};

/// A single playable track.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub id: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub duration: u32,
    #[serde(default)]
    pub artist: Option<Artist>,
    #[serde(default)]
    pub artists: Option<Vec<Artist>>,
    #[serde(default)]
    pub album: Option<Album>,
    #[serde(default)]
    pub audio_quality: Option<String>,
    #[serde(default)]
    #[allow(clippy::struct_field_names, reason = "named as in TIDAL's answers and the caches on disk")]
    pub track_number: Option<u32>,
    /// Video thumbnail UUID (videos carry `imageId` instead of an album cover).
    #[serde(default)]
    pub image_id: Option<String>,
    #[serde(default)]
    pub explicit: Option<bool>,
    #[serde(default)]
    pub url: Option<String>,
}

impl Track {
    /// All artists of the track (main and featured), without duplicates.
    pub fn artist_list(&self) -> Vec<Artist> {
        let mut list: Vec<Artist> = Vec::new();
        for a in self.artists.iter().flatten().chain(self.artist.iter()) {
            if !a.name.is_empty() && !list.iter().any(|x| x.id == a.id && x.name == a.name) {
                list.push(a.clone());
            }
        }
        list
    }

    /// Every artist name, comma separated.
    pub fn artist_name(&self) -> String {
        self.artist_list()
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn album_title(&self) -> String {
        self.album
            .as_ref()
            .map_or_default(|a| a.title.clone())
    }

    /// The cover UUID, taken from the album or a video thumbnail.
    fn cover_id(&self) -> Option<&str> {
        self.album
            .as_ref()
            .and_then(|a| a.cover.as_deref())
            .or(self.image_id.as_deref())
    }

    /// A `https://resources.tidal.com/images/...` URL for the given square size.
    pub fn cover_url(&self, size: u32) -> Option<String> {
        self.cover_id().map(|id| tidal_image_url(id, size))
    }

    pub fn duration_label(&self) -> String {
        format_duration(f64::from(self.duration))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "ArtistWire")]
pub struct Artist {
    pub id: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub picture: Option<String>,
}

/// An artist as TIDAL sends it. An artist without a photo of their own has `picture: null` in
/// some answers (listening activity, the v2 pages) and the cover TIDAL shows for them in
/// `selectedAlbumCoverFallback`; other answers put that cover in `picture` already.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtistWire {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    picture: Option<String>,
    #[serde(default)]
    selected_album_cover_fallback: Option<String>,
}

impl From<ArtistWire> for Artist {
    fn from(w: ArtistWire) -> Self {
        Self { id: w.id, name: w.name, picture: w.picture.or(w.selected_album_cover_fallback) }
    }
}

impl Artist {
    pub fn picture_url(&self, size: u32) -> Option<String> {
        self.picture.as_deref().map(|id| tidal_image_url(id, size))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Album {
    pub id: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub cover: Option<String>,
    /// The id of the looping video that goes with the cover (only some albums have one).
    #[serde(default, rename = "videoCover")]
    pub video_cover: Option<String>,
    #[serde(default)]
    pub artists: Vec<Artist>,
    #[serde(default)]
    pub artist: Option<Artist>,
    #[serde(default)]
    pub number_of_tracks: Option<u32>,
    #[serde(default)]
    pub release_date: Option<String>,
    /// "ALBUM", "EP" or "SINGLE".
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub explicit: Option<bool>,
}

/// TIDAL lists one release several times (clean and explicit versions,
/// re-registrations under new ids). Keep one per title and type: preferably
/// the explicit one with the most tracks, otherwise the original (lowest id).
pub fn dedupe_albums(albums: Vec<Album>) -> Vec<Album> {
    let key = |a: &Album| {
        let title = a.title.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
        (title, a.kind.clone().unwrap_or_default())
    };
    let rank = |a: &Album| (a.explicit.unwrap_or(false), a.number_of_tracks.unwrap_or(0), std::cmp::Reverse(a.id));
    let mut best: std::collections::HashMap<(String, String), usize> = std::collections::HashMap::new();
    for (i, album) in albums.iter().enumerate() {
        best.entry(key(album))
            .and_modify(|j| {
                if rank(album) > rank(&albums[*j]) {
                    *j = i;
                }
            })
            .or_insert(i);
    }
    // keep the original order
    let keep: std::collections::HashSet<usize> = best.into_values().collect();
    albums.into_iter().enumerate().filter(|(i, _)| keep.contains(i)).map(|(_, a)| a).collect()
}

impl Album {
    /// The release year, if known.
    pub fn year(&self) -> Option<&str> {
        self.release_date.as_deref().and_then(|d| d.get(..4))
    }

    /// A playlist-shaped handle so albums can share the collection views.
    pub fn as_playlist(&self) -> Playlist {
        Playlist {
            uuid: format!("album:{}", self.id),
            title: self.title.clone(),
            square_image: self.cover_url(320),
            creator: Some(PlaylistCreator {
                id: None,
                name: Some(self.artist_names()),
            }),
            ..Default::default()
        }
    }

    pub fn cover_url(&self, size: u32) -> Option<String> {
        self.cover.as_deref().map(|id| tidal_image_url(id, size))
    }

    pub fn artist_names(&self) -> String {
        if self.artists.is_empty() {
            return self.artist.as_ref().map_or_default(|a| a.name.clone());
        }
        self.artists
            .iter()
            .map(|a| a.name.clone())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Playlist {
    pub uuid: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub square_image: Option<String>,
    #[serde(default)]
    pub number_of_tracks: Option<u32>,
    #[serde(default)]
    pub number_of_videos: Option<u32>,
    #[serde(default)]
    pub creator: Option<PlaylistCreator>,
}

impl Playlist {
    /// A ready-to-use square cover URL (playlist covers are already full URLs).
    pub fn cover_url(&self) -> Option<String> {
        normalize_image(self.square_image.as_deref().or(self.image.as_deref()))
    }

    pub fn track_count(&self) -> u32 {
        self.number_of_tracks.unwrap_or(0) + self.number_of_videos.unwrap_or(0)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistCreator {
    #[serde(default)]
    pub id: Option<u64>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResults {
    #[serde(default)]
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub albums: Vec<Album>,
    #[serde(default)]
    pub artists: Vec<Artist>,
    #[serde(default)]
    pub playlists: Vec<Playlist>,
}

impl SearchResults {
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
            && self.albums.is_empty()
            && self.artists.is_empty()
            && self.playlists.is_empty()
    }
}

/// A track of a playlist being imported from another service.
#[derive(Debug, Clone, Default)]
pub struct ImportTrack {
    pub title: String,
    /// Artist names, comma separated.
    pub artists: String,
    /// Length in seconds.
    pub duration: u32,
}

/// Song lyrics; `synced` holds (seconds, line) pairs when timestamps exist.
#[derive(Debug, Clone, Default)]
pub struct Lyrics {
    pub plain: String,
    pub synced: Vec<(f64, String)>,
}

impl Lyrics {
    pub fn is_empty(&self) -> bool {
        self.plain.trim().is_empty() && self.synced.is_empty()
    }
}

/// One credit role (Composer, Producer, …) and the people in it.
#[derive(Debug, Clone, Default)]
pub struct CreditGroup {
    pub role: String,
    pub people: Vec<(String, Option<u64>)>,
}

/// Everything shown on an artist page.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArtistPage {
    pub artist: Artist,
    pub top_tracks: Vec<Track>,
    pub albums: Vec<Album>,
    pub eps: Vec<Album>,
    pub singles: Vec<Album>,
    pub compilations: Vec<Album>,
    /// False while further parts are still being fetched.
    pub done: bool,
}

/// Resolved stream information for a track.
#[derive(Debug, Clone, Default)]
#[allow(dead_code, reason = "bit depth and sample rate are not shown yet")]
pub struct StreamInfo {
    pub source: crate::manifest::Source,
    pub codec: Option<String>,
    pub audio_quality: Option<String>,
    pub bit_depth: Option<u32>,
    pub sample_rate: Option<u32>,
    /// `ReplayGain` of the track (dB) and its peak (1.0 = full scale), for volume normalization.
    pub replay_gain: Option<f32>,
    pub peak: Option<f32>,
    /// The same for its album.
    pub album_replay_gain: Option<f32>,
    pub album_peak: Option<f32>,
}

/// Turn `https://resources.tidal.com/images/<uuid>/<size>.jpg` from a raw
/// UUID, or pass through an already-complete URL.
pub fn tidal_image_url(id: &str, size: u32) -> String {
    let path = id.replace('-', "/");
    format!("https://resources.tidal.com/images/{path}/{size}x{size}.jpg")
}

fn normalize_image(value: Option<&str>) -> Option<String> {
    let v = value?.trim();
    if v.is_empty() {
        None
    } else if v.starts_with("http") {
        Some(v.to_string())
    } else {
        Some(tidal_image_url(v, 320))
    }
}

pub fn format_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "--:--".to_string();
    }
    let total = secs as u64;
    let m = total / 60;
    let s = total % 60;
    format!("{m}:{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn album(id: u64, title: &str, kind: &str, tracks: u32, explicit: bool) -> Album {
        Album {
            id,
            title: title.into(),
            kind: Some(kind.into()),
            number_of_tracks: Some(tracks),
            explicit: Some(explicit),
            ..Default::default()
        }
    }

    #[test]
    fn duplicate_releases_collapse_to_one() {
        let list = vec![
            album(3, "Meteora", "ALBUM", 13, false),
            album(1, "Meteora", "ALBUM", 13, false),
            album(7, "Kamikaze", "ALBUM", 13, false),
            album(5, "Kamikaze", "ALBUM", 13, true),
            album(9, "Kamikaze ", "ALBUM", 13, true),
            album(8, "Houdini", "SINGLE", 1, true),
            album(2, "Houdini", "ALBUM", 12, true),
            album(4, "Waiting for the End", "SINGLE", 2, false),
            album(6, "waiting for the end", "SINGLE", 3, false),
        ];
        let ids: Vec<u64> = dedupe_albums(list).iter().map(|a| a.id).collect();
        // lowest id wins ties, explicit and longer versions win otherwise;
        // a single and an album of the same name stay apart
        assert_eq!(ids, vec![1, 5, 8, 2, 6]);
    }
}

/// One month of TIDAL's "My Activity": how much was played, and which artists most.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ActivityMonth {
    pub year: i32,
    pub month: u32,
    pub title: String,
    pub streams: u64,
    pub artists: Vec<(Artist, u64)>,
}

/// A year of listening, put together from the months TIDAL reports.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Rewind {
    pub year: i32,
    /// The years TIDAL has activity for, newest first.
    pub years: Vec<i32>,
    /// The months of the year, oldest first.
    pub months: Vec<ActivityMonth>,
    /// TIDAL's playlists of the songs played most: the year's, then its months' (newest first).
    #[serde(default)]
    pub playlists: Vec<Playlist>,
}

impl Rewind {
    pub fn streams(&self) -> u64 {
        self.months.iter().map(|m| m.streams).sum()
    }

    /// The year's artists by streams, most played first.
    pub fn top_artists(&self) -> Vec<(Artist, u64)> {
        let mut by_id: std::collections::HashMap<u64, (Artist, u64)> = std::collections::HashMap::new();
        for (artist, n) in self.months.iter().flat_map(|m| m.artists.iter()) {
            let entry = by_id.entry(artist.id).or_insert_with(|| (artist.clone(), 0));
            entry.1 += n;
            if entry.0.picture.is_none() {
                entry.0.picture.clone_from(&artist.picture);
            }
        }
        let mut list: Vec<(Artist, u64)> = by_id.into_values().collect();
        list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));
        list
    }
}

#[cfg(test)]
mod rewind_tests {
    use super::*;

    #[test]
    fn an_artist_without_a_photo_gets_the_cover_tidal_shows_for_them() {
        let own: Artist = serde_json::from_value(serde_json::json!({"id": 1, "name": "A", "picture": "p", "selectedAlbumCoverFallback": "c"})).unwrap();
        assert_eq!(own.picture.as_deref(), Some("p"));
        let none: Artist = serde_json::from_value(serde_json::json!({"id": 2, "name": "B", "picture": null, "selectedAlbumCoverFallback": "c"})).unwrap();
        assert_eq!(none.picture.as_deref(), Some("c"));
        let bare: Artist = serde_json::from_value(serde_json::json!({"id": 3})).unwrap();
        assert!(bare.picture.is_none() && bare.name.is_empty());
        // what is kept on disk reads back the same
        let back: Artist = serde_json::from_str(&serde_json::to_string(&none).unwrap()).unwrap();
        assert_eq!(back.picture.as_deref(), Some("c"));
    }

    #[test]
    fn the_year_adds_up_its_months() {
        let a = |id: u64, name: &str| Artist { id, name: name.into(), picture: None };
        let r = Rewind {
            year: 2026,
            years: vec![2026],
            months: vec![
                ActivityMonth { year: 2026, month: 1, title: "Jan".into(), streams: 10, artists: vec![(a(1, "A"), 6), (a(2, "B"), 4)] },
                ActivityMonth { year: 2026, month: 2, title: "Feb".into(), streams: 20, artists: vec![(a(2, "B"), 15), (a(3, "C"), 5)] },
            ],
            playlists: Vec::new(),
        };
        assert_eq!(r.streams(), 30);
        let top: Vec<(u64, u64)> = r.top_artists().iter().map(|(a, n)| (a.id, *n)).collect();
        assert_eq!(top, [(2, 19), (1, 6), (3, 5)]);
    }
}

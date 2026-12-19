//! TIDAL API client.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use anyhow::{anyhow, Context, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{Album, Artist, CreditGroup, Lyrics, Playlist, PlaylistCreator, SearchResults, StreamInfo, Track};

const AUTH_URL: &str = "https://auth.tidal.com/v1/oauth2";
const API_URL: &str = "https://api.tidal.com/v1";
const OPENAPI_URL: &str = "https://openapi.tidal.com/v2";
const API_V2_URL: &str = "https://api.tidal.com/v2";
const CLIENT_VERSION: &str = "2026.9.15";

const PLAYBACKINFO_SUB_STATUS_RANGE: std::ops::RangeInclusive<u64> = 4000..=4999;

/// Device-code client credentials (decoded from SONE's embedded config).
pub const CLIENT_ID: &str = "fX2JxdmntZWK0ixT";
pub const CLIENT_SECRET: &str = "1Nn9AfDAjxrgJFJbKNWLeAyKGVGmINuXPPLHVXAvxAg=";

/// Centre-crop to a square, at most 1280 px, as JPEG.
fn square_jpeg(bytes: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory(bytes).context("This file is not a readable image")?;
    let side = img.width().min(img.height());
    let mut square = img.crop_imm((img.width() - side) / 2, (img.height() - side) / 2, side, side);
    if side > 1280 {
        square = square.resize(1280, 1280, image::imageops::FilterType::Lanczos3);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    square
        .to_rgb8()
        .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90))
        .context("encoding the cover")?;
    Ok(out.into_inner())
}

fn sub_status(body: &str) -> Option<u64> {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("subStatus").cloned())
        .and_then(|s| match s.as_u64() {
            Some(n) => Some(n),
            None => s
                .as_f64()
                .filter(|f| f.is_finite() && f.fract() == 0.0 && *f >= 0.0)
                .map(|f| f as u64),
        })
}

fn is_playbackinfo_sub_status(body: &str) -> bool {
    sub_status(body).is_some_and(|s| PLAYBACKINFO_SUB_STATUS_RANGE.contains(&s))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Tokens {
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub expires_in: u64,
    #[serde(default)]
    pub token_type: String,
    #[serde(default)]
    pub user_id: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceAuth {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    pub interval: u64,
}

pub enum Poll {
    Pending,
    SlowDown,
    Done(Box<Tokens>),
}

/// Qualities from best to smallest.
const QUALITIES: [&str; 4] = ["HI_RES_LOSSLESS", "LOSSLESS", "HIGH", "LOW"];

/// The sign-in could not be renewed (it was revoked or has run out): the user has to sign in again.
#[derive(Debug, thiserror::Error)]
#[error("Your TIDAL session has expired. Please sign in again.")]
pub struct SessionExpired;

/// Is `error` (or anything it was caused by) an expired session?
pub fn is_session_expired(error: &anyhow::Error) -> bool {
    error.chain().any(<dyn std::error::Error + 'static>::is::<SessionExpired>)
}

/// The tokens, shared by every copy of the client (a refresh by one is seen by all).
#[derive(Default)]
struct Auth {
    access: String,
    refresh: String,
}

/// Called with the new tokens after every successful refresh (so they can be saved).
pub type TokenSink = Arc<dyn Fn(Tokens) + Send + Sync>;

/// Cheap to clone: the copies share the HTTP connection pool and the sign-in, so requests can
/// run side by side (a song starts while an artist page is still loading).
#[derive(Clone)]
pub struct TidalClient {
    http: reqwest::Client,
    auth: Arc<RwLock<Auth>>,
    /// Only one refresh at a time; the others wait for its result.
    refreshing: Arc<tokio::sync::Mutex<()>>,
    pub user_id: Option<u64>,
    pub country_code: String,
    /// Index into `QUALITIES` of the best quality to ask for.
    max_quality: Arc<AtomicUsize>,
    on_tokens: Option<TokenSink>,
}

impl TidalClient {
    pub fn new(country_code: String) -> Result<Self> {
        let http = crate::http::client(Duration::from_secs(60))?;
        Ok(Self {
            http,
            auth: Arc::default(),
            refreshing: Arc::default(),
            user_id: None,
            country_code,
            max_quality: Arc::new(AtomicUsize::new(0)),
            on_tokens: None,
        })
    }

    pub fn http(&self) -> reqwest::Client {
        self.http.clone()
    }

    /// Where refreshed tokens are reported.
    pub fn on_tokens(&mut self, sink: TokenSink) {
        self.on_tokens = Some(sink);
    }

    /// The best quality to stream: `HI_RES_LOSSLESS`, `LOSSLESS`, `HIGH` or `LOW`.
    pub fn set_max_quality(&self, quality: &str) {
        let index = QUALITIES.iter().position(|q| *q == quality).unwrap_or(0);
        self.max_quality.store(index, Ordering::Relaxed);
    }

    fn access(&self) -> String {
        self.auth.read().map_or_default(|a| a.access.clone())
    }

    fn refresh_token(&self) -> String {
        self.auth.read().map_or_default(|a| a.refresh.clone())
    }

    pub fn set_tokens(&mut self, tokens: &Tokens) {
        if let Ok(mut auth) = self.auth.write() {
            auth.access.clone_from(&tokens.access_token);
            auth.refresh.clone_from(&tokens.refresh_token);
        }
        if tokens.user_id.is_some() {
            self.user_id = tokens.user_id;
        }
    }

    /// Forget the sign-in (every copy of the client).
    pub fn clear_tokens(&mut self) {
        if let Ok(mut auth) = self.auth.write() {
            *auth = Auth::default();
        }
        self.user_id = None;
    }

    pub fn has_refresh_token(&self) -> bool {
        !self.refresh_token().is_empty()
    }

    pub fn current_tokens(&self) -> Tokens {
        Tokens {
            access_token: self.access(),
            refresh_token: self.refresh_token(),
            expires_in: 0,
            token_type: "Bearer".to_string(),
            user_id: self.user_id,
        }
    }

    // ---- Authentication -------------------------------------------------

    pub async fn device_authorization(&self) -> Result<DeviceAuth> {
        let form = [
            ("client_id", CLIENT_ID),
            ("client_secret", CLIENT_SECRET),
            ("scope", "r_usr w_usr w_sub"),
        ];
        let resp = self
            .http
            .post(format!("{AUTH_URL}/device_authorization"))
            .form(&form)
            .send()
            .await?;
        let status = resp.status();
        let body = crate::http::text(resp, crate::http::MAX_API).await.unwrap_or_default();
        if !status.is_success() {
            return Err(anyhow!("device_authorization failed ({status}): {}", truncate(&body, 200)));
        }
        serde_json::from_str(&body).context("parsing device_authorization")
    }

    pub async fn poll_device_token(&mut self, device_code: &str) -> Result<Poll> {
        let form = [
            ("client_id", CLIENT_ID),
            ("client_secret", CLIENT_SECRET),
            ("device_code", device_code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("scope", "r_usr w_usr w_sub"),
        ];
        let resp = self
            .http
            .post(format!("{AUTH_URL}/token"))
            .form(&form)
            .send()
            .await?;
        let status = resp.status();
        let body = crate::http::text(resp, crate::http::MAX_API).await.unwrap_or_default();

        if status.as_u16() == 400 {
            if body.contains("authorization_pending") {
                return Ok(Poll::Pending);
            }
            if body.contains("slow_down") {
                return Ok(Poll::SlowDown);
            }
        }
        if !status.is_success() {
            return Err(anyhow!("token poll failed ({status}): {}", truncate(&body, 200)));
        }

        let tokens: Tokens = serde_json::from_str(&body).context("parsing tokens")?;
        self.set_tokens(&tokens);
        Ok(Poll::Done(Box::new(tokens)))
    }

    /// Get a new access token after `stale` was refused. If another copy of the client already
    /// did that meanwhile, its result is used instead of asking TIDAL again.
    async fn renew(&mut self, stale: &str) -> Result<()> {
        let lock = self.refreshing.clone();
        let _turn = lock.lock().await;
        if self.access() != stale && !self.access().is_empty() {
            return Ok(());
        }
        self.refresh().await.map(|_| ())
    }

    pub async fn refresh(&mut self) -> Result<Tokens> {
        let refresh_token = self.refresh_token();
        if refresh_token.is_empty() {
            return Err(anyhow!("no refresh token"));
        }
        let form = [
            ("client_id", CLIENT_ID),
            ("client_secret", CLIENT_SECRET),
            ("refresh_token", refresh_token.as_str()),
            ("grant_type", "refresh_token"),
            ("scope", "r_usr w_usr w_sub"),
        ];
        let resp = self
            .http
            .post(format!("{AUTH_URL}/token"))
            .form(&form)
            .send()
            .await?;
        let status = resp.status();
        let body = crate::http::text(resp, crate::http::MAX_API).await.unwrap_or_default();
        if !status.is_success() {
            // the refresh token itself was refused: only a new sign-in helps
            if status == reqwest::StatusCode::UNAUTHORIZED
                || (status == reqwest::StatusCode::BAD_REQUEST && body.contains("invalid_grant"))
            {
                return Err(anyhow::Error::new(SessionExpired));
            }
            return Err(anyhow!("token refresh failed ({status}): {}", truncate(&body, 200)));
        }
        let tokens: Tokens = serde_json::from_str(&body).context("parsing refreshed tokens")?;
        if tokens.access_token.is_empty() {
            return Err(anyhow!("token refresh returned no access token"));
        }
        let merged = Tokens {
            refresh_token: if tokens.refresh_token.is_empty() { refresh_token } else { tokens.refresh_token.clone() },
            user_id: tokens.user_id.or(self.user_id),
            ..tokens
        };
        if let Ok(mut auth) = self.auth.write() {
            // signed out while the refresh was under way: don't bring the old sign-in back
            if auth.refresh.is_empty() {
                return Err(anyhow!("signed out"));
            }
            auth.access.clone_from(&merged.access_token);
            auth.refresh.clone_from(&merged.refresh_token);
        }
        if let Some(sink) = &self.on_tokens {
            sink(merged.clone());
        }
        Ok(merged)
    }

    // ---- Authenticated reads -------------------------------------------

    /// GET JSON with one automatic token refresh on 401.
    async fn get_value(&mut self, url: &str, query: &[(&str, &str)]) -> Result<Value> {
        let mut refreshed = false;
        loop {
            let token = self.access();
            let mut req = self.http.get(url).query(query);
            if url.contains("/v2/") {
                req = req.header("x-tidal-client-version", CLIENT_VERSION);
            }
            if !token.is_empty() {
                req = req.header("Authorization", format!("Bearer {token}"));
            }
            let began = std::time::Instant::now();
            let resp = req.send().await?;
            let status = resp.status();
            // the address without its query (ids only; the token travels in a header)
            log::debug!("GET {url} -> {} in {:?}", status.as_u16(), began.elapsed());
            if status == reqwest::StatusCode::UNAUTHORIZED {
                let body = crate::http::text(resp, crate::http::MAX_API).await.unwrap_or_default();
                if is_playbackinfo_sub_status(&body) {
                    return Err(anyhow!("HTTP {status} for {url}: {}", truncate(&body, 200)));
                }
                if !refreshed && self.has_refresh_token() {
                    refreshed = true;
                    self.renew(&token).await?;
                    continue;
                }
                return Err(anyhow!("HTTP {status} for {url}: {}", truncate(&body, 200)));
            }
            let body = crate::http::text(resp, crate::http::MAX_API).await.unwrap_or_default();
            if !status.is_success() {
                return Err(anyhow!("HTTP {status} for {url}: {}", truncate(&body, 200)));
            }
            return serde_json::from_str(&body).context("invalid JSON response");
        }
    }

    /// Authenticated write request (form body) with one token refresh on 401.
    async fn write(
        &mut self,
        method: reqwest::Method,
        url: &str,
        form: &[(&str, &str)],
        etag: Option<&str>,
    ) -> Result<String> {
        let mut refreshed = false;
        loop {
            let token = self.access();
            let mut req = self
                .http
                .request(method.clone(), url)
                .header("Authorization", format!("Bearer {token}"));
            if !form.is_empty() {
                req = req.form(form);
            }
            if let Some(etag) = etag {
                req = req.header("If-None-Match", etag);
            }
            let resp = req.send().await?;
            let status = resp.status();
            let body = crate::http::text(resp, crate::http::MAX_API).await.unwrap_or_default();
            if status == reqwest::StatusCode::UNAUTHORIZED && !refreshed && self.has_refresh_token() {
                refreshed = true;
                self.renew(&token).await?;
                continue;
            }
            if !status.is_success() {
                return Err(anyhow!("HTTP {status}: {}", truncate(&body, 200)));
            }
            return Ok(body);
        }
    }

    pub async fn set_liked(&mut self, track_id: u64, liked: bool) -> Result<()> {
        let user_id = self.user_id.ok_or_else(|| anyhow!("not signed in"))?;
        let cc = self.country_code.clone();
        if liked {
            self.write(
                reqwest::Method::POST,
                &format!("{API_URL}/users/{user_id}/favorites/tracks"),
                &[("trackIds", &track_id.to_string()), ("countryCode", &cc)],
                None,
            )
            .await?;
        } else {
            self.write(
                reqwest::Method::DELETE,
                &format!("{API_URL}/users/{user_id}/favorites/tracks/{track_id}?countryCode={cc}"),
                &[],
                None,
            )
            .await?;
        }
        Ok(())
    }

    /// The playlist's `ETag`, which TIDAL requires for every edit.
    async fn playlist_etag(&mut self, uuid: &str) -> Result<String> {
        Ok(self.playlist_state(uuid).await?.0)
    }

    /// The playlist's `ETag` and how many entries it has (songs and videos), read together.
    async fn playlist_state(&mut self, uuid: &str) -> Result<(String, Option<usize>)> {
        let cc = self.country_code.clone();
        let mut refreshed = false;
        loop {
            let token = self.access();
            let resp = self
                .http
                .get(format!("{API_URL}/playlists/{uuid}"))
                .query(&[("countryCode", &cc)])
                .header("Authorization", format!("Bearer {token}"))
                .send()
                .await?;
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED && !refreshed && self.has_refresh_token() {
                refreshed = true;
                self.renew(&token).await?;
                continue;
            }
            if !resp.status().is_success() {
                return Err(anyhow!("Could not read playlist ({})", resp.status()));
            }
            let etag = resp
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
                .ok_or_else(|| anyhow!("no ETag from TIDAL"))?;
            let entries = resp.json::<Value>().await.ok().as_ref().and_then(entry_count);
            return Ok((etag, entries));
        }
    }

    /// Change a playlist's title and description.
    pub async fn update_playlist(&mut self, uuid: &str, title: &str, description: &str) -> Result<()> {
        let cc = self.country_code.clone();
        let etag = self.playlist_etag(uuid).await?;
        self.write(
            reqwest::Method::POST,
            &format!("{API_URL}/playlists/{uuid}?countryCode={cc}"),
            &[("title", title), ("description", description)],
            Some(&etag),
        )
        .await?;
        Ok(())
    }

    /// One JSON:API request to TIDAL's `OpenAPI` (artworks and relationships).
    async fn openapi(&mut self, method: reqwest::Method, path: &str, body: Option<&Value>) -> Result<Value> {
        let mut refreshed = false;
        loop {
            let token = self.access();
            let mut req = self
                .http
                .request(method.clone(), format!("{OPENAPI_URL}{path}"))
                .header("Authorization", format!("Bearer {token}"))
                .header("x-tidal-client-version", CLIENT_VERSION)
                .query(&[("countryCode", self.country_code.as_str())]);
            if let Some(body) = body {
                req = req.header("Content-Type", "application/vnd.api+json").json(body);
            }
            let resp = req.send().await?;
            let status = resp.status();
            let text = crate::http::text(resp, crate::http::MAX_API).await.unwrap_or_default();
            if status == reqwest::StatusCode::UNAUTHORIZED && !refreshed && self.has_refresh_token() {
                refreshed = true;
                self.renew(&token).await?;
                continue;
            }
            if !status.is_success() {
                return Err(anyhow!("HTTP {status} for {path}: {}", truncate(&text, 300)));
            }
            // 204 answers have no body
            return Ok(serde_json::from_str(&text).unwrap_or(Value::Null));
        }
    }

    /// Upload `image` (any format the decoder knows) as the playlist's cover.
    pub async fn set_playlist_cover(&mut self, uuid: &str, image: &[u8]) -> Result<()> {
        use base64::Engine;
        let jpeg = square_jpeg(image)?;
        let digest = md5::compute(&jpeg);
        let hex = format!("{digest:x}");
        let content_md5 = base64::engine::general_purpose::STANDARD.encode(digest.0);

        // 1. announce the artwork and get an upload link
        let created = self
            .openapi(
                reqwest::Method::POST,
                "/artworks",
                Some(&serde_json::json!({
                    "data": { "type": "artworks", "attributes": {
                        "mediaType": "IMAGE",
                        "sourceFile": { "md5Hash": hex, "size": jpeg.len() }
                    } }
                })),
            )
            .await?;
        let id = created
            .pointer("/data/id")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("TIDAL returned no artwork ID"))?
            .to_string();
        let href = created
            .pointer("/data/attributes/sourceFile/uploadLink/href")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("TIDAL returned no upload link"))?
            .to_string();

        // 2. upload the bytes (no authorization here)
        let put = self
            .http
            .put(&href)
            .header("content-md5", content_md5)
            .header("Content-Type", "image/jpeg")
            .timeout(Duration::from_secs(120))
            .body(jpeg)
            .send()
            .await?;
        if !put.status().is_success() {
            return Err(anyhow!("Image upload failed ({})", put.status()));
        }

        // 3. link it as the playlist's cover. TIDAL often accepts this right
        // away; if it isn't done processing yet, wait for it and try again.
        let link = serde_json::json!({ "data": [{ "type": "artworks", "id": id }] });
        let path = format!("/playlists/{uuid}/relationships/coverArt");
        let mut ready = false;
        for _ in 0..40 {
            let art = self.openapi(reqwest::Method::GET, &format!("/artworks/{id}"), None).await?;
            let status = art
                .pointer("/data/attributes/sourceFile/status/technicalFileStatus")
                .and_then(Value::as_str)
                .unwrap_or("");
            match status {
                "OK" => {
                    ready = true;
                    break;
                }
                "" | "UPLOAD_REQUESTED" | "PROCESSING" => tokio::time::sleep(Duration::from_millis(250)).await,
                other => return Err(anyhow!("TIDAL could not process the image ({other})")),
            }
        }
        if !ready {
            return Err(anyhow!("TIDAL took too long to process the image"));
        }
        self.openapi(reqwest::Method::PATCH, &path, Some(&link)).await?;
        Ok(())
    }

    /// Remove a custom cover: TIDAL goes back to the generated one.
    pub async fn remove_playlist_cover(&mut self, uuid: &str) -> Result<()> {
        self.openapi(
            reqwest::Method::PATCH,
            &format!("/playlists/{uuid}/relationships/coverArt"),
            Some(&serde_json::json!({ "data": [] })),
        )
        .await?;
        Ok(())
    }

    pub async fn delete_playlist(&mut self, uuid: &str) -> Result<()> {
        let cc = self.country_code.clone();
        let etag = self.playlist_etag(uuid).await?;
        self.write(
            reqwest::Method::DELETE,
            &format!("{API_URL}/playlists/{uuid}?countryCode={cc}"),
            &[],
            Some(&etag),
        )
        .await?;
        Ok(())
    }

    /// Create an empty playlist and return its uuid.
    pub async fn create_playlist(&mut self, title: &str) -> Result<String> {
        let user_id = self.user_id.ok_or_else(|| anyhow!("not signed in"))?;
        let cc = self.country_code.clone();
        let body = self
            .write(
                reqwest::Method::POST,
                &format!("{API_URL}/users/{user_id}/playlists?countryCode={cc}"),
                &[("title", title), ("description", "")],
                None,
            )
            .await?;
        serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v.get("uuid").and_then(Value::as_str).map(str::to_string))
            .ok_or_else(|| anyhow!("TIDAL returned no playlist ID"))
    }

    /// Append many tracks to a playlist, in order.
    pub async fn add_tracks(&mut self, uuid: &str, track_ids: &[u64]) -> Result<()> {
        let cc = self.country_code.clone();
        let mut added = 0usize;
        for chunk in track_ids.chunks(50) {
            let etag = self.playlist_etag(uuid).await?;
            let ids = chunk.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
            self.write(
                reqwest::Method::POST,
                &format!("{API_URL}/playlists/{uuid}/items?countryCode={cc}"),
                &[("trackIds", &ids), ("onDupes", "SKIP"), ("toIndex", &added.to_string())],
                Some(&etag),
            )
            .await?;
            added += chunk.len();
        }
        Ok(())
    }

    /// Append a track to one of the user's playlists. Returns false if it was
    /// already in there.
    pub async fn add_to_playlist(&mut self, uuid: &str, track_id: u64) -> Result<bool> {
        let cc = self.country_code.clone();
        let (etag, entries) = self.playlist_state(uuid).await?;
        let end = match entries {
            Some(n) => n,
            // the playlist did not say: its list of entries does
            None => self
                .get_value(&format!("{API_URL}/playlists/{uuid}/items"), &[("countryCode", &cc), ("limit", "1")])
                .await?
                .get("totalNumberOfItems")
                .and_then(Value::as_u64)
                .map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX)),
        };
        // at the end, after the songs already in there (TIDAL puts it where `toIndex` says)
        let body = self
            .write(
                reqwest::Method::POST,
                &format!("{API_URL}/playlists/{uuid}/items?countryCode={cc}"),
                &[
                    ("trackIds", &track_id.to_string()),
                    ("onDupes", "SKIP"),
                    ("toIndex", &end.to_string()),
                ],
                Some(&etag),
            )
            .await?;
        let added = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v.get("addedItemIds").and_then(Value::as_array).map(|a| !a.is_empty()))
            .unwrap_or(true);
        Ok(added)
    }

    /// Take a track out of one of the user's playlists. The same track can be in there more
    /// than once: `occurrence` says which of them (0 = the first). Returns false if it was not
    /// in there (any more).
    pub async fn remove_from_playlist(&mut self, uuid: &str, track_id: u64, occurrence: usize) -> Result<bool> {
        let cc = self.country_code.clone();
        // the tag first: should the playlist change meanwhile, TIDAL refuses the removal
        let etag = self.playlist_etag(uuid).await?;
        let mut seen = 0usize;
        let mut offset = 0usize;
        let index = loop {
            let offset_s = offset.to_string();
            let value = self
                .get_value(&format!("{API_URL}/playlists/{uuid}/items"), &[("countryCode", &cc), ("limit", "100"), ("offset", &offset_s)])
                .await?;
            let items = value.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
            if let Some(k) = find_item(&items, track_id, occurrence, &mut seen) {
                break offset + k;
            }
            let total = value.get("totalNumberOfItems").and_then(Value::as_u64).unwrap_or(0);
            offset += items.len();
            if items.is_empty() || offset as u64 >= total {
                return Ok(false);
            }
        };
        self.write(reqwest::Method::DELETE, &format!("{API_URL}/playlists/{uuid}/items/{index}?countryCode={cc}"), &[], Some(&etag))
            .await?;
        Ok(true)
    }

    pub async fn session_info(&mut self) -> Result<(u64, String)> {
        let value = self.get_value(&format!("{API_URL}/sessions"), &[]).await?;
        let user_id = value
            .get("userId")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("no userId in session"))?;
        let country = value
            .get("countryCode")
            .and_then(Value::as_str)
            .unwrap_or(&self.country_code)
            .to_string();
        self.user_id = Some(user_id);
        self.country_code.clone_from(&country);
        Ok((user_id, country))
    }

    /// Display name and (optional) profile picture UUID of a user.
    pub async fn user_profile(&mut self, user_id: u64) -> Result<(String, Option<String>)> {
        let cc = self.country_code.clone();
        let value = self
            .get_value(
                &format!("{API_URL}/users/{user_id}"),
                &[("countryCode", &cc)],
            )
            .await?;
        let name = value
            .get("profileName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| value.get("username").and_then(Value::as_str))
            .or_else(|| value.get("firstName").and_then(Value::as_str))
            .unwrap_or("TIDAL User")
            .to_string();
        let picture = value
            .get("picture")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok((name, picture))
    }

    /// The user's liked tracks, newest first.
    pub async fn favorite_tracks(&mut self, user_id: u64) -> Result<Vec<Track>> {
        let cc = self.country_code.clone();
        let mut tracks = Vec::new();
        let mut offset = 0u32;
        loop {
            let offset_s = offset.to_string();
            let value = self
                .get_value(
                    &format!("{API_URL}/users/{user_id}/favorites/tracks"),
                    &[
                        ("countryCode", &cc),
                        ("limit", "100"),
                        ("offset", &offset_s),
                        ("order", "DATE"),
                        ("orderDirection", "DESC"),
                    ],
                )
                .await?;
            let items = value
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let total = value
                .get("totalNumberOfItems")
                .and_then(Value::as_u64)
                .unwrap_or(items.len() as u64);
            let fetched = items.len() as u32;
            tracks.extend(items.into_iter().filter_map(|v| parse_playlist_item(&v)));
            if fetched == 0 || tracks.len() as u64 >= total {
                break;
            }
            offset += fetched;
        }
        Ok(tracks)
    }

    pub async fn user_playlists(&mut self, user_id: u64) -> Result<Vec<Playlist>> {
        let cc = self.country_code.clone();
        let mut items: Vec<Value> = Vec::new();
        // in pages of 100 (people with more playlists than that saw only the first 100)
        for page in 0..20u32 {
            let offset = (page * 100).to_string();
            let value = self
                .get_value(
                    &format!("{API_URL}/users/{user_id}/playlists"),
                    &[("countryCode", &cc), ("limit", "100"), ("offset", &offset)],
                )
                .await?;
            let batch = value.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
            let fetched = batch.len();
            items.extend(batch);
            let total = value.get("totalNumberOfItems").and_then(Value::as_u64).unwrap_or(0) as usize;
            if fetched < 100 || items.len() >= total {
                break;
            }
        }
        // Only playlists the user created themselves (not followed ones).
        Ok(items
            .into_iter()
            .filter_map(|v| parse_playlist(&v))
            .filter(|p| {
                p.creator
                    .as_ref()
                    .and_then(|c| c.id)
                    .is_none_or(|id| id == user_id || id == 0)
            })
            .collect())
    }

    pub async fn playlist_tracks(&mut self, uuid: &str) -> Result<Vec<Track>> {
        let cc = self.country_code.clone();
        let mut tracks = Vec::new();
        let mut offset = 0u32;
        let page = 100u32;
        loop {
            let offset_s = offset.to_string();
            let limit_s = page.to_string();
            let value = self
                .get_value(
                    &format!("{API_URL}/playlists/{uuid}/items"),
                    &[
                        ("countryCode", &cc),
                        ("limit", &limit_s),
                        ("offset", &offset_s),
                    ],
                )
                .await?;
            let items = value
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let total = value
                .get("totalNumberOfItems")
                .and_then(Value::as_u64)
                .unwrap_or(items.len() as u64);
            let fetched = items.len() as u32;
            tracks.extend(items.iter().filter_map(parse_playlist_item));
            if fetched == 0 || tracks.len() as u64 >= total {
                break;
            }
            offset += fetched;
        }
        Ok(tracks)
    }

    /// Page through a track list endpoint. `wrapped` lists nest each track in `item`.
    async fn paged_tracks(&mut self, url: &str, wrapped: bool, max: usize) -> Result<Vec<Track>> {
        let cc = self.country_code.clone();
        let mut tracks = Vec::new();
        let mut offset = 0u32;
        loop {
            let offset_s = offset.to_string();
            let value = self
                .get_value(
                    url,
                    &[("countryCode", &cc), ("limit", "100"), ("offset", &offset_s)],
                )
                .await?;
            let items = value
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let total = value
                .get("totalNumberOfItems")
                .and_then(Value::as_u64)
                .unwrap_or(items.len() as u64);
            let fetched = items.len() as u32;
            for entry in items {
                let entry = if wrapped { entry } else { serde_json::json!({ "item": entry }) };
                if let Some(track) = parse_playlist_item(&entry) {
                    tracks.push(track);
                }
            }
            if fetched == 0 || tracks.len() as u64 >= total || tracks.len() >= max {
                break;
            }
            offset += fetched;
        }
        Ok(tracks)
    }

    /// Tracks of any collection: playlists, `mix:<id>`, `album:<id>`, `artist:<id>`.
    pub async fn collection_tracks(&mut self, uuid: &str) -> Result<Vec<Track>> {
        if let Some(id) = uuid.strip_prefix("mix:") {
            self.paged_tracks(&format!("{API_URL}/mixes/{id}/items"), true, 500).await
        } else if let Some(id) = uuid.strip_prefix("album:") {
            self.paged_tracks(&format!("{API_URL}/albums/{id}/items"), true, 500).await
        } else if let Some(id) = uuid.strip_prefix("artist:") {
            self.paged_tracks(&format!("{API_URL}/artists/{id}/toptracks"), false, 50).await
        } else {
            self.playlist_tracks(uuid).await
        }
    }

    pub async fn artist_info(&mut self, id: u64) -> Result<Artist> {
        let cc = self.country_code.clone();
        let value = self
            .get_value(&format!("{API_URL}/artists/{id}"), &[("countryCode", &cc)])
            .await?;
        serde_json::from_value(value).context("parsing artist")
    }

    /// An album's details (its type, track count, release date).
    pub async fn album_info(&mut self, id: u64) -> Result<Album> {
        let cc = self.country_code.clone();
        let value = self
            .get_value(&format!("{API_URL}/albums/{id}"), &[("countryCode", &cc)])
            .await?;
        serde_json::from_value(value).context("parsing album")
    }

    /// An artist's releases; `filter` is `ALBUMS`, `EPSANDSINGLES` or `COMPILATIONS`.
    /// Newest first.
    /// All releases of an artist for one filter, each release once. TIDAL
    /// hands them out in pages of 100 and lists many releases several times.
    pub async fn artist_albums(&mut self, id: u64, filter: &str) -> Result<Vec<Album>> {
        let cc = self.country_code.clone();
        let mut albums: Vec<Album> = Vec::new();
        // (the compilation list of a big artist runs into the thousands: first page only)
        let pages = if filter == "COMPILATIONS" { 1 } else { 6 };
        for page in 0..pages {
            let offset = (page * 100).to_string();
            let value = self
                .get_value(
                    &format!("{API_URL}/artists/{id}/albums"),
                    &[("countryCode", &cc), ("filter", filter), ("limit", "100"), ("offset", &offset)],
                )
                .await?;
            let items = value.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
            let count = items.len();
            albums.extend(items.into_iter().filter_map(|v| serde_json::from_value(v).ok()));
            let total = value.get("totalNumberOfItems").and_then(Value::as_u64).unwrap_or(0) as usize;
            if count < 100 || (page + 1) * 100 >= total {
                break;
            }
        }
        let mut albums = crate::model::dedupe_albums(albums);
        albums.sort_by(|a, b| b.release_date.cmp(&a.release_date));
        Ok(albums)
    }

    /// Lyrics for a track; empty when TIDAL has none.
    pub async fn lyrics(&mut self, id: u64) -> Result<Lyrics> {
        let cc = self.country_code.clone();
        let value = match self
            .get_value(
                &format!("{API_URL}/tracks/{id}/lyrics"),
                &[("countryCode", &cc), ("deviceType", "BROWSER"), ("locale", "en_US")],
            )
            .await
        {
            Ok(v) => v,
            Err(e) if e.to_string().contains("404") => return Ok(Lyrics::default()),
            Err(e) => return Err(e),
        };
        let plain = value.get("lyrics").and_then(Value::as_str).unwrap_or("").to_string();
        let synced = value
            .get("subtitles")
            .and_then(Value::as_str)
            .map_or_default(parse_synced_lyrics);
        Ok(Lyrics { plain, synced })
    }

    /// Songwriters, performers, producers and engineers of a track.
    pub async fn credits(&mut self, id: u64) -> Result<Vec<CreditGroup>> {
        let cc = self.country_code.clone();
        let value = match self
            .get_value(&format!("{API_URL}/tracks/{id}/credits"), &[("countryCode", &cc)])
            .await
        {
            Ok(v) => v,
            Err(e) if e.to_string().contains("404") => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        Ok(value
            .as_array()
            .map_or_default(|groups| {
                groups
                    .iter()
                    .filter_map(|g| {
                        let role = g.get("type")?.as_str()?.to_string();
                        let people: Vec<_> = g
                            .get("contributors")?
                            .as_array()?
                            .iter()
                            .filter_map(|c| {
                                Some((c.get("name")?.as_str()?.to_string(), c.get("id").and_then(Value::as_u64)))
                            })
                            .collect();
                        (!people.is_empty()).then_some(CreditGroup { role, people })
                    })
                    .collect()
            }))
    }

    pub async fn track(&mut self, id: u64) -> Result<Track> {
        let cc = self.country_code.clone();
        let value = self
            .get_value(&format!("{API_URL}/tracks/{id}"), &[("countryCode", &cc)])
            .await?;
        parse_playlist_item(&serde_json::json!({ "item": value })).ok_or_else(|| anyhow!("Could not read track"))
    }

    pub async fn album(&mut self, id: u64) -> Result<Album> {
        let cc = self.country_code.clone();
        let value = self
            .get_value(&format!("{API_URL}/albums/{id}"), &[("countryCode", &cc)])
            .await?;
        serde_json::from_value(value).context("parsing album")
    }

    pub async fn playlist(&mut self, uuid: &str) -> Result<Playlist> {
        let cc = self.country_code.clone();
        let value = self
            .get_value(&format!("{API_URL}/playlists/{uuid}"), &[("countryCode", &cc)])
            .await?;
        parse_playlist(&value).ok_or_else(|| anyhow!("Could not read playlist"))
    }

    /// Similar tracks chosen by TIDAL's algorithm (used for autoplay).
    pub async fn track_radio(&mut self, track_id: u64) -> Result<Vec<Track>> {
        self.paged_tracks(&format!("{API_URL}/tracks/{track_id}/radio"), false, 100).await
    }

    /// Personal mixes (Daily Discovery, New Arrivals, My Mix …) and editorial
    /// playlists, as titled sections.
    /// TIDAL's "My Activity" for a year (the newest one with activity if `year` is `None`):
    /// the streams and top artists of each month. TIDAL offers no yearly figures, top songs or
    /// minutes to apps; the year is the sum of its months.
    pub async fn rewind(&mut self, year: Option<i32>) -> Result<crate::model::Rewind> {
        let cc = self.country_code.clone();
        let query = [("countryCode", cc.as_str()), ("locale", "en_US"), ("deviceType", "BROWSER")];
        let timeline = self.get_value(&format!("{API_V2_URL}/my-activity/timeline"), &query).await?;
        let periods: Vec<(i32, u32, String)> = timeline
            .get("timeline")
            .and_then(Value::as_array)
            .map_or_default(|list| {
                list.iter()
                    .filter_map(|p| {
                        let year = i32::try_from(p.get("year")?.as_i64()?).ok()?;
                        let month = u32::try_from(p.get("month")?.as_u64()?).ok().filter(|m| (1..=12).contains(m))?;
                        Some((year, month, p.get("title").and_then(Value::as_str).unwrap_or_default().to_string()))
                    })
                    .collect()
            });
        let mut years: Vec<i32> = periods.iter().map(|p| p.0).collect();
        years.sort_unstable_by(|a, b| b.cmp(a));
        years.dedup();
        let year = year.filter(|y| years.contains(y)).or_else(|| years.first().copied()).ok_or_else(|| anyhow!("TIDAL has no listening activity for this account yet"))?;
        let mut months = Vec::new();
        for (y, month, title) in periods.into_iter().filter(|p| p.0 == year) {
            let (y_s, m_s) = (y.to_string(), month.to_string());
            let q = [("countryCode", cc.as_str()), ("locale", "en_US"), ("deviceType", "BROWSER"), ("year", y_s.as_str()), ("month", m_s.as_str())];
            let v = match self.get_value(&format!("{API_V2_URL}/my-activity/top-artists"), &q).await {
                Ok(v) => v,
                Err(e) => {
                    log::debug!("no activity for {y}-{month}: {}", crate::http::describe(&e));
                    continue;
                }
            };
            let artists = v
                .get("artists")
                .and_then(Value::as_array)
                .map_or_default(|list| {
                    list.iter()
                        .filter_map(|a| {
                            let artist: crate::model::Artist = serde_json::from_value(a.get("artist")?.clone()).ok()?;
                            Some((artist, a.get("nrOfStreams").and_then(Value::as_u64).unwrap_or(0)))
                        })
                        .collect()
                });
            let streams = v.get("totalNrOfStreams").and_then(Value::as_u64).unwrap_or(0);
            months.push(crate::model::ActivityMonth { year: y, month, title, streams, artists });
        }
        months.sort_by_key(|m| m.month);
        let playlists = match self.history_mixes_dated().await {
            Ok(list) => {
                let y = year.to_string();
                list.into_iter().filter(|(date, _)| date.split('-').next() == Some(y.as_str())).map(|(_, p)| p).collect()
            }
            Err(e) => {
                log::debug!("no listening history playlists: {}", crate::http::describe(&e));
                Vec::new()
            }
        };
        Ok(crate::model::Rewind { year, years, months, playlists })
    }

    /// TIDAL's playlists of the songs the account played most: of all time, of each year and of
    /// each month, newest first (the "Your listening history" of TIDAL's home page).
    pub async fn history_mixes(&mut self) -> Result<Vec<Playlist>> {
        Ok(self.history_mixes_dated().await?.into_iter().map(|(_, p)| p).collect())
    }

    /// The same, each with its date: `2026-11`, `2026` or `alltime`.
    async fn history_mixes_dated(&mut self) -> Result<Vec<(String, Playlist)>> {
        let cc = self.country_code.clone();
        let query = [("countryCode", cc.as_str()), ("locale", "en_US"), ("deviceType", "BROWSER"), ("platform", "WEB"), ("limit", "50")];
        let page = self.get_value(&format!("{API_V2_URL}/home/pages/HISTORY_MIXES/view-all"), &query).await?;
        Ok(page.get("items").and_then(Value::as_array).map_or_default(|items| items.iter().filter_map(parse_history_mix).collect()))
    }

    pub async fn home_sections(&mut self) -> Result<Vec<(String, Vec<Playlist>)>> {
        let cc = self.country_code.clone();
        let query = [("countryCode", cc.as_str()), ("deviceType", "BROWSER"), ("locale", "en_US")];
        let mut sections: Vec<(String, Vec<Playlist>)> = Vec::new();

        let for_you = self.get_value(&format!("{API_URL}/pages/for_you"), &query).await?;
        let mut mixes = Vec::new();
        for module in page_modules(&for_you) {
            let title = module.get("title").and_then(Value::as_str).unwrap_or("");
            if module.get("type").and_then(Value::as_str) != Some("MIX_LIST")
                || !title.to_lowercase().contains("mix")
            {
                continue;
            }
            for item in module_items(module) {
                if let Some(mix) = parse_mix(item) {
                    if !mixes.iter().any(|m: &Playlist| m.uuid == mix.uuid) {
                        mixes.push(mix);
                    }
                }
            }
        }
        if !mixes.is_empty() {
            sections.push(("Mixes for you".to_string(), mixes));
        }
        match self.history_mixes().await {
            Ok(history) if !history.is_empty() => sections.push(("Your listening history".to_string(), history)),
            Ok(_) => {}
            Err(e) => log::debug!("no listening history playlists: {}", crate::http::describe(&e)),
        }

        if let Ok(home) = self.get_value(&format!("{API_URL}/pages/home"), &query).await {
            for module in page_modules(&home) {
                if module.get("type").and_then(Value::as_str) != Some("PLAYLIST_LIST") {
                    continue;
                }
                let title = module.get("title").and_then(Value::as_str).unwrap_or("Playlists");
                let mut list: Vec<Playlist> = module_items(module)
                    .into_iter()
                    .filter_map(|v| parse_playlist(&v.clone()))
                    .collect();
                for pl in &mut list {
                    if pl.creator.is_none() {
                        pl.creator = Some(PlaylistCreator { id: None, name: Some("TIDAL".into()) });
                    }
                }
                if !list.is_empty() {
                    sections.push((title.to_string(), list));
                }
            }
        }
        Ok(sections)
    }

    pub async fn search(&mut self, query: &str) -> Result<SearchResults> {
        let cc = self.country_code.clone();
        let value = self
            .get_value(
                &format!("{API_V2_URL}/search"),
                &[
                    ("query", query),
                    ("countryCode", &cc),
                    ("limit", "30"),
                    ("types", "ARTISTS,ALBUMS,TRACKS,PLAYLISTS"),
                    ("includeContributors", "true"),
                    ("includeUserPlaylists", "true"),
                    ("supportsUserData", "true"),
                    ("locale", "en_US"),
                    ("deviceType", "BROWSER"),
                ],
            )
            .await?;

        let section = |key: &str| -> Vec<Value> {
            value
                .get(key)
                .and_then(|s| s.get("items"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };

        let mut tracks: Vec<Track> = section("tracks")
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect();
        for t in &mut tracks {
            backfill_artist(t);
        }
        let mut albums: Vec<Album> = section("albums")
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect();
        let artists: Vec<Artist> = section("artists")
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect();
        let playlists: Vec<Playlist> = section("playlists")
            .into_iter()
            .filter_map(|v| parse_playlist(&v))
            .collect();

        // v2 album entries carry `artists` (plural); our Album only keeps the
        // singular fields it needs, so nothing extra to backfill here.
        for _ in &mut albums {}

        Ok(SearchResults {
            tracks,
            albums,
            artists,
            playlists,
        })
    }

    /// Resolve the stream of a track in the best quality TIDAL offers.
    /// Hi-res streams come as DASH, which the player can't read, so they are
    /// skipped (for good, once seen) in favour of lossless FLAC.
    pub async fn stream_info(&mut self, track_id: u64) -> Result<StreamInfo> {
        let max = self.max_quality.load(Ordering::Relaxed);
        self.stream_info_from(track_id, max).await
    }

    /// The stream of a song to save, in `quality` (TIDAL's name) or the next one there is.
    pub async fn download_info(&mut self, track_id: u64, quality: &str) -> Result<StreamInfo> {
        let max = QUALITIES.iter().position(|q| *q == quality).unwrap_or(0);
        self.stream_info_from(track_id, max).await
    }

    async fn stream_info_from(&mut self, track_id: u64, max: usize) -> Result<StreamInfo> {
        let mut last = anyhow!("no stream available");
        // the chosen quality and below; the better ones only if none of those exists
        let max = max.min(QUALITIES.len() - 1);
        let order = QUALITIES[max..].iter().chain(QUALITIES[..max].iter().rev());
        for &quality in order {
            match self.stream_info_at(track_id, quality).await {
                Ok(info) => return Ok(info),
                Err(e) => {
                    if is_session_expired(&e) {
                        return Err(e);
                    }
                    log::debug!("stream in {quality} unavailable: {e:#}");
                    last = e;
                }
            }
        }
        Err(last)
    }

    async fn stream_info_at(&mut self, track_id: u64, quality: &str) -> Result<StreamInfo> {
        let cc = self.country_code.clone();
        let value = self
            .get_value(
                &format!("{API_URL}/tracks/{track_id}/playbackinfopostpaywall"),
                &[
                    ("countryCode", &cc),
                    ("audioquality", quality),
                    ("playbackmode", "STREAM"),
                    ("assetpresentation", "FULL"),
                ],
            )
            .await?;

        let mime = value
            .get("manifestMimeType")
            .and_then(Value::as_str)
            .unwrap_or("");
        let manifest_b64 = value
            .get("manifest")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("no manifest in playback info"))?;
        if manifest_b64.len() > crate::manifest::MAX_MPD.div_ceil(3) * 4 {
            return Err(anyhow!("stream manifest too large"));
        }
        let raw = base64::engine::general_purpose::STANDARD
            .decode(manifest_b64)
            .context("decoding manifest")?;
        let manifest = String::from_utf8(raw).context("manifest is not UTF-8")?;
        let parsed = crate::manifest::parse(mime, &manifest)?;
        log::debug!("stream of {track_id} in {quality}: {} ({})", parsed.source.host(), mime);

        Ok(StreamInfo {
            source: parsed.source,
            codec: parsed.codec,
            audio_quality: value
                .get("audioQuality")
                .and_then(Value::as_str)
                .map(str::to_string),
            bit_depth: value
                .get("bitDepth")
                .and_then(Value::as_u64)
                .map(|v| v as u32),
            sample_rate: value
                .get("sampleRate")
                .and_then(Value::as_u64)
                .map(|v| v as u32),
            replay_gain: value.get("trackReplayGain").and_then(Value::as_f64).map(|v| v as f32),
            peak: value.get("trackPeakAmplitude").and_then(Value::as_f64).map(|v| v as f32),
            album_replay_gain: value.get("albumReplayGain").and_then(Value::as_f64).map(|v| v as f32),
            album_peak: value.get("albumPeakAmplitude").and_then(Value::as_f64).map(|v| v as f32),
        })
    }
}

/// Parse LRC-style lines (`[mm:ss.xx] text`).
fn parse_synced_lyrics(text: &str) -> Vec<(f64, String)> {
    text.lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix('[')?;
            let (stamp, text) = rest.split_once(']')?;
            let (min, sec) = stamp.split_once(':')?;
            let at = min.parse::<f64>().ok()? * 60.0 + sec.parse::<f64>().ok()?;
            Some((at, text.trim().to_string()))
        })
        .collect()
}

fn page_modules(page: &Value) -> Vec<&Value> {
    page.get("rows")
        .and_then(Value::as_array)
        .map_or_default(|rows| {
            rows.iter()
                .filter_map(|r| r.get("modules").and_then(Value::as_array))
                .flatten()
                .collect()
        })
}

fn module_items(module: &Value) -> Vec<&Value> {
    module
        .get("pagedList")
        .and_then(|p| p.get("items"))
        .and_then(Value::as_array)
        .map_or_default(|a| a.iter().collect())
}

/// A TIDAL-made mix, presented as a playlist with the id `mix:<id>`.
fn parse_mix(value: &Value) -> Option<Playlist> {
    let id = value.get("id")?.as_str()?;
    let mix_type = value.get("mixType").and_then(Value::as_str).unwrap_or("");
    if mix_type.contains("VIDEO") {
        return None;
    }
    let image = value
        .get("images")
        .and_then(|i| i.get("MEDIUM").or_else(|| i.get("SMALL")))
        .and_then(|i| i.get("url"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(Playlist {
        uuid: format!("mix:{id}"),
        title: value.get("title")?.as_str()?.to_string(),
        description: value.get("subTitle").and_then(Value::as_str).map(str::to_string),
        square_image: image,
        creator: Some(PlaylistCreator { id: None, name: Some("TIDAL".into()) }),
        ..Default::default()
    })
}

/// One of TIDAL's "most listened" mixes (of all time, a year or a month), with its date, as a
/// playlist with the id `mix:<id>`.
fn parse_history_mix(item: &Value) -> Option<(String, Playlist)> {
    if item.get("type").and_then(Value::as_str) != Some("MIX") {
        return None;
    }
    let data = item.get("data")?;
    let id = data.get("id")?.as_str()?;
    let date = data.get("mixDate").and_then(Value::as_str).unwrap_or_default().to_string();
    let shown = data.get("titleTextInfo").and_then(|t| t.get("text")).and_then(Value::as_str).filter(|t| !t.is_empty());
    let (title, description) = match data.get("type").and_then(Value::as_str)? {
        "HISTORY_ALLTIME_MIX" => (shown.unwrap_or("My Most Listened").to_string(), "Of all time".to_string()),
        "HISTORY_YEARLY_MIX" => (format!("Rewind {}", shown.unwrap_or(&date)), "Your most played of the year".to_string()),
        "HISTORY_MONTHLY_MIX" => (shown?.to_string(), "Your most played of the month".to_string()),
        _ => return None,
    };
    let image = data.get("mixImages").and_then(Value::as_array).and_then(|images| {
        images.iter().find(|i| i.get("size").and_then(Value::as_str) == Some("MEDIUM")).or_else(|| images.first())
    });
    let playlist = Playlist {
        uuid: format!("mix:{id}"),
        title,
        description: Some(description),
        square_image: image.and_then(|i| i.get("url")).and_then(Value::as_str).map(str::to_string),
        creator: Some(PlaylistCreator { id: None, name: Some("TIDAL".into()) }),
        ..Default::default()
    };
    Some((date, playlist))
}

fn parse_playlist(value: &Value) -> Option<Playlist> {
    let mut playlist: Playlist = serde_json::from_value(value.clone()).ok()?;
    if playlist.square_image.is_none() {
        playlist.square_image = value
            .get("squareImage")
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    if playlist.creator.is_none() {
        if let Some(creator) = value.get("creator") {
            playlist.creator = serde_json::from_value::<PlaylistCreator>(creator.clone()).ok();
        }
    }
    Some(playlist)
}

/// How many entries (songs and videos) a playlist has, from its description.
fn entry_count(playlist: &Value) -> Option<usize> {
    let count = |key: &str| playlist.get(key).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
    Some(count("numberOfTracks")? + count("numberOfVideos").unwrap_or(0))
}

/// Where the `occurrence`-th entry of `track_id` stands in a page of playlist items, counting on
/// from the `seen` ones in earlier pages (which this page's add to). Only entries that are shown
/// as songs count, the same ones the app numbers.
fn find_item(items: &[Value], track_id: u64, occurrence: usize, seen: &mut usize) -> Option<usize> {
    for (k, entry) in items.iter().enumerate() {
        if parse_playlist_item(entry).is_some_and(|t| t.id == track_id) {
            if *seen == occurrence {
                return Some(k);
            }
            *seen += 1;
        }
    }
    None
}

fn parse_playlist_item(entry: &Value) -> Option<Track> {
    let mut inner = entry.get("item")?.clone();
    if inner.get("duration").is_none_or(Value::is_null) {
        if let Some(obj) = inner.as_object_mut() {
            obj.insert("duration".to_string(), Value::from(0u32));
        }
    }
    let mut track: Track = serde_json::from_value(inner.clone()).ok()?;
    if track.image_id.is_none() {
        track.image_id = inner
            .get("imageId")
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    backfill_artist(&mut track);
    Some(track)
}

fn backfill_artist(track: &mut Track) {
    if track.artist.is_none() {
        if let Some(list) = &track.artists {
            track.artist = list.first().cloned();
        }
    }
}

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

#[cfg(test)]
mod live_tests {
    use super::*;

    /// The year of listening: `cargo test live_rewind -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network and a TIDAL sign-in"]
    fn live_rewind() {
        let cfg = crate::config::Settings::load();
        let tokens = Tokens { access_token: cfg.access_token.clone(), refresh_token: cfg.refresh_token.clone(), expires_in: 0, token_type: "Bearer".into(), user_id: cfg.user_id };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut c = TidalClient::new(cfg.country_code.clone()).unwrap();
            c.set_tokens(&tokens);
            let r = c.rewind(None).await.unwrap();
            println!("year {} of {:?}: {} months, {} streams, {} artists", r.year, r.years, r.months.len(), r.streams(), r.top_artists().len());
            println!("playlists {:?}", r.playlists.iter().map(|p| &p.title).collect::<Vec<_>>());
            let without: Vec<_> = r.top_artists().into_iter().filter(|(a, _)| a.picture.is_none()).map(|(a, _)| a.name).collect();
            println!("{} artists without a picture: {without:?}", without.len());
            assert!(!r.months.is_empty() && r.top_artists().iter().all(|(a, _)| a.id != 0 && !a.name.is_empty()));
        });
    }

    /// Manual smoke test against the real API: `cargo test live -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network and a TIDAL sign-in"]
    fn live_home_radio_collections() {
        let cfg = crate::config::Settings::load();
        let tokens = Tokens {
            access_token: cfg.access_token.clone(),
            refresh_token: cfg.refresh_token.clone(),
            expires_in: 0,
            token_type: "Bearer".into(),
            user_id: cfg.user_id,
        };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut c = TidalClient::new(cfg.country_code.clone()).unwrap();
            c.set_tokens(&tokens);
            let sections = c.home_sections().await.unwrap();
            for (t, l) in &sections {
                println!("{t}: {} -> {:?}", l.len(), l.iter().take(3).map(|p| (&p.uuid, &p.title, p.cover_url())).collect::<Vec<_>>());
            }
            let mix = &sections[0].1[0];
            let t = c.collection_tracks(&mix.uuid).await.unwrap();
            println!("mix {} tracks, first {:?}", t.len(), t.first().map(|t| (&t.title, t.artist_name())));
            let r = c.track_radio(t[0].id).await.unwrap();
            println!("radio {} first {:?}", r.len(), r.first().map(|t| &t.title));
            let a = c.collection_tracks("album:573283").await.unwrap();
            println!("album {}", a.len());
            let ar = c.collection_tracks("artist:17275").await.unwrap();
            println!("artist {}", ar.len());
            let s = c.search("eminem").await.unwrap();
            println!("search a={} ar={} pl={} t={} first album cover {:?} artists {}", s.albums.len(), s.artists.len(), s.playlists.len(), s.tracks.len(), s.albums.first().map(|a| (a.cover_url(160), a.artist_names())), s.artists.first().is_some_and(|a| a.picture_url(160).is_some()));
        });
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Creates a throw-away playlist, sets description and cover, reads it back
    /// and deletes it: `cargo test live_playlist_edit -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network and a TIDAL sign-in"]
    fn live_playlist_edit() {
        let cfg = crate::config::Settings::load();
        let tokens = Tokens {
            access_token: cfg.access_token.clone(),
            refresh_token: cfg.refresh_token.clone(),
            user_id: cfg.user_id,
            ..Default::default()
        };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut c = TidalClient::new(cfg.country_code.clone()).unwrap();
            c.set_tokens(&tokens);
            let uuid = c.create_playlist("oxytide api test (deleted right away)").await.unwrap();
            println!("created {uuid}");
            let result = async {
                let t = std::time::Instant::now();
                c.update_playlist(&uuid, "oxytide api test (deleted right away)", "a test description").await?;
                println!("update_playlist {:?}", t.elapsed());
                let p = c.playlist(&uuid).await?;
                println!("description now: {:?}", p.description);
                let img = std::fs::read("assets/icon.png")?;
                let t = std::time::Instant::now();
                c.set_playlist_cover(&uuid, &img).await?;
                println!("set_playlist_cover {:?}", t.elapsed());
                let cc = c.country_code.clone();
                let v1 = c.get_value(&format!("{API_URL}/playlists/{uuid}"), &[("countryCode", &cc)]).await?;
                let sq = v1.get("squareImage").and_then(Value::as_str).unwrap_or("").replace('-', "/");
                let r = c.http.get(format!("https://resources.tidal.com/images/{sq}/320x320.jpg")).send().await?;
                println!("CDN {} {:?}", r.status(), r.headers().get("content-length"));
                println!("with cover: square {sq}");
                c.remove_playlist_cover(&uuid).await?;
                let after = c.playlist(&uuid).await?;
                println!("after removal: square {:?} image {:?}", after.square_image, after.image);
                let v2 = c.openapi(reqwest::Method::GET, &format!("/playlists/{uuid}?include=coverArt"), None).await?;
                println!("V2: {}", serde_json::to_string(&v2)?);
                anyhow::Ok(())
            }
            .await;
            c.delete_playlist(&uuid).await.unwrap();
            println!("deleted {uuid}");
            result.unwrap();
        });
    }

    /// Creates a throw-away playlist with three liked songs, takes the middle one out, adds it
    /// again (at the end), checks each step and deletes the playlist:
    /// `cargo test live_playlist_remove -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network and a TIDAL sign-in"]
    fn live_playlist_remove() {
        let cfg = crate::config::Settings::load();
        let tokens = Tokens { access_token: cfg.access_token.clone(), refresh_token: cfg.refresh_token.clone(), user_id: cfg.user_id, ..Default::default() };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut c = TidalClient::new(cfg.country_code.clone()).unwrap();
            c.set_tokens(&tokens);
            let liked = c.favorite_tracks(cfg.user_id.unwrap()).await.unwrap();
            let ids: Vec<u64> = liked.iter().map(|t| t.id).take(3).collect();
            assert_eq!(ids.len(), 3, "needs three liked songs");
            let uuid = c.create_playlist("oxytide api test (deleted right away)").await.unwrap();
            let result = async {
                c.add_tracks(&uuid, &ids).await?;
                let before: Vec<u64> = c.playlist_tracks(&uuid).await?.iter().map(|t| t.id).collect();
                println!("in it: {before:?}");
                let removed = c.remove_from_playlist(&uuid, ids[1], 0).await?;
                let after: Vec<u64> = c.playlist_tracks(&uuid).await?.iter().map(|t| t.id).collect();
                println!("removed {removed}, left: {after:?}");
                let again = c.remove_from_playlist(&uuid, ids[1], 0).await?;
                // a song added later goes at the end
                let added = c.add_to_playlist(&uuid, ids[1]).await?;
                let last: Vec<u64> = c.playlist_tracks(&uuid).await?.iter().map(|t| t.id).collect();
                println!("added {added}, now: {last:?}");
                anyhow::ensure!(before == ids && removed && after == [ids[0], ids[2]] && !again, "unexpected result");
                anyhow::ensure!(added && last == [ids[0], ids[2], ids[1]], "not added at the end");
                anyhow::Ok(())
            }
            .await;
            c.delete_playlist(&uuid).await.unwrap();
            println!("deleted the test playlist");
            result.unwrap();
        });
    }

    /// Which artist pages show the same release more than once?
    /// `cargo test live_artist_dupes -- --ignored --nocapture`.
    /// `cargo test live_hires -- --ignored --nocapture`: finds a hi-res track among the favourites,
    /// fetches its DASH stream's first segments and decodes them. Prints no addresses or tokens.
    #[test]
    #[ignore = "needs the network and a TIDAL sign-in"]
    fn live_hires_dash() {
        let _ = env_logger::builder().is_test(true).format_timestamp_millis().try_init();
        let cfg = crate::config::Settings::load();
        let tokens = Tokens {
            access_token: cfg.access_token.clone(),
            refresh_token: cfg.refresh_token.clone(),
            expires_in: 0,
            token_type: "Bearer".into(),
            user_id: cfg.user_id,
        };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut c = TidalClient::new(cfg.country_code.clone()).unwrap();
            c.set_tokens(&tokens);
            let favs = c.favorite_tracks(cfg.user_id.unwrap()).await.unwrap();
            for track in favs.iter().take(25) {
                let Ok(info) = c.stream_info_at(track.id, "HI_RES_LOSSLESS").await else { continue };
                println!("{}: {:?} codec {:?} {:?} bit {:?} Hz", track.id, info.audio_quality, info.codec, info.bit_depth, info.sample_rate);
                let crate::manifest::Source::Segments { media, .. } = &info.source else { continue };
                println!("  DASH: {} segments", media.len());
                let (ready, pcm) = crate::audio::decode_some(info.source.clone(), info.codec.clone(), 0.0, 48_000, 200_000).unwrap();
                let samples = pcm.len();
                println!("  decoded {samples} samples, {:.1} s long; from 60 s:", ready.duration);
                let (ready, pcm) = crate::audio::decode_some(info.source.clone(), info.codec.clone(), 60.0, 48_000, 48_000).unwrap();
                println!("  began at {:.2} s, {} samples", ready.start, pcm.len());
                assert!(pcm.len() == 96_000 && (ready.start - 60.0).abs() < 0.1);
                // the same track as one FLAC file, and in AAC
                for quality in ["LOSSLESS", "HIGH"] {
                    let info = c.stream_info_at(track.id, quality).await.unwrap();
                    let kind = if matches!(info.source, crate::manifest::Source::File(_)) { "file" } else { "segments" };
                    let t = std::time::Instant::now();
                    let (ready, pcm) = crate::audio::decode_some(info.source.clone(), info.codec.clone(), 0.0, 48_000, 4800).unwrap();
                    let first = t.elapsed();
                    let t = std::time::Instant::now();
                    let (seeked, _) = crate::audio::decode_some(info.source.clone(), info.codec.clone(), 120.0, 48_000, 4800).unwrap();
                    println!("  {quality} ({kind}, {:?}): {:.1} s, first 100 ms after {first:?}, seek to {:.2} s after {:?}", info.codec, ready.duration, seeked.start, t.elapsed());
                    assert_eq!(pcm.len(), 9600);
                    assert!((seeked.start - 120.0).abs() < 0.1);
                }
                assert!(samples > 100_000);
                return;
            }
            panic!("no hi-res DASH track among the first 25 favourites");
        });
    }

    #[test]
    #[ignore = "needs the network and a TIDAL sign-in"]
    fn live_artist_dupes() {
        let cfg = crate::config::Settings::load();
        let tokens = Tokens {
            access_token: cfg.access_token.clone(),
            refresh_token: cfg.refresh_token.clone(),
            user_id: cfg.user_id,
            ..Default::default()
        };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut c = TidalClient::new(cfg.country_code.clone()).unwrap();
            c.set_tokens(&tokens);
            for name in ["Linkin Park", "Eminem", "Taylor Swift"] {
                let found = c.search(name).await.unwrap();
                let artist = &found.artists[0];
                println!("== {} ({})", artist.name, artist.id);
                for filter in ["ALBUMS", "EPSANDSINGLES", "COMPILATIONS"] {
                    let cc = c.country_code.clone();
                    let v = c
                        .get_value(
                            &format!("{API_URL}/artists/{}/albums", artist.id),
                            &[("countryCode", &cc), ("filter", filter), ("limit", "100")],
                        )
                        .await
                        .unwrap();
                    let items = v.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
                    println!("-- {filter}: {} items (totalNumberOfItems {:?})", items.len(), v.get("totalNumberOfItems"));
                    let mut seen: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
                    for a in &items {
                        let title = a.get("title").and_then(Value::as_str).unwrap_or("").to_lowercase();
                        seen.entry(title).or_default().push(format!(
                            "id={} type={} tracks={} explicit={} q={} date={}",
                            a.get("id").unwrap_or(&Value::Null),
                            a.get("type").unwrap_or(&Value::Null),
                            a.get("numberOfTracks").unwrap_or(&Value::Null),
                            a.get("explicit").unwrap_or(&Value::Null),
                            a.get("audioQuality").unwrap_or(&Value::Null),
                            a.get("releaseDate").unwrap_or(&Value::Null),
                        ));
                    }
                    for (title, list) in seen.iter().filter(|(_, l)| l.len() > 1).take(2) {
                        println!("   DUP {title}: {} entries", list.len());
                    }
                    let deduped = c.artist_albums(artist.id, filter).await.unwrap();
                    let mut titles: Vec<(String, String)> = deduped
                        .iter()
                        .map(|a| (a.title.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" "), a.kind.clone().unwrap_or_default()))
                        .collect();
                    let before = titles.len();
                    titles.sort();
                    titles.dedup();
                    println!("   after dedupe: {} items for {} raw, {} distinct titles", before, items.len(), titles.len());
                    assert_eq!(before, titles.len());
                }
            }
        });
    }
}

#[cfg(test)]
mod history_tests {
    use super::{entry_count, find_item, parse_history_mix};
    use serde_json::json;

    #[test]
    fn a_new_song_goes_after_every_entry_of_the_playlist() {
        assert_eq!(entry_count(&json!({"uuid": "x", "numberOfTracks": 12, "numberOfVideos": 2})), Some(14));
        assert_eq!(entry_count(&json!({"numberOfTracks": 0})), Some(0));
        assert_eq!(entry_count(&json!({"title": "no counts"})), None);
    }

    #[test]
    fn the_song_to_take_out_is_found_also_when_it_is_in_a_playlist_twice() {
        let song = |id: u64| json!({"type": "track", "item": {"id": id, "title": "t", "duration": 1}});
        let first = [song(1), song(7), json!({"type": "video", "item": "nothing to show"}), song(7)];
        let second = [song(3), song(7)];
        let mut seen = 0;
        assert_eq!(find_item(&first, 7, 0, &mut seen), Some(1));
        let mut seen = 0;
        assert_eq!(find_item(&first, 7, 1, &mut seen), Some(3));
        // the third one is on the next page
        let mut seen = 0;
        assert_eq!(find_item(&first, 7, 2, &mut seen), None);
        assert_eq!(seen, 2);
        assert_eq!(find_item(&second, 7, 2, &mut seen), Some(1));
        let mut seen = 0;
        assert_eq!(find_item(&first, 99, 0, &mut seen), None);
    }

    #[test]
    fn listening_history_mixes_become_playlists() {
        let month = json!({"type": "MIX", "data": {"type": "HISTORY_MONTHLY_MIX", "id": "008f", "mixDate": "2026-11",
            "titleTextInfo": {"text": "November 2026"},
            "mixImages": [{"size": "SMALL", "url": "s"}, {"size": "MEDIUM", "url": "m"}]}});
        let (date, p) = parse_history_mix(&month).unwrap();
        assert_eq!((date.as_str(), p.uuid.as_str(), p.title.as_str(), p.square_image.as_deref()), ("2026-11", "mix:008f", "November 2026", Some("m")));
        let year = json!({"type": "MIX", "data": {"type": "HISTORY_YEARLY_MIX", "id": "0094", "mixDate": "2026", "titleTextInfo": {"text": "2026"}}});
        assert_eq!(parse_history_mix(&year).unwrap().1.title, "Rewind 2026");
        // other mixes and other items are not part of it
        assert!(parse_history_mix(&json!({"type": "MIX", "data": {"type": "TRACK_MIX", "id": "1"}})).is_none());
        assert!(parse_history_mix(&json!({"type": "PLAYLIST", "data": {}})).is_none());
    }
}

//! Optional "now playing" overlay for streaming and recording.
//!
//! A tiny HTTP server (localhost, or all interfaces if asked) with two independent parts:
//! - the overlay page (`/`): a transparent card for a browser source,
//! - the API (`/api/now`, `/api/cover`): what plays now and next, as JSON.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PAGE: &str = include_str!("overlay.html");

/// One track as the API describes it.
#[derive(Clone, Default, PartialEq)]
pub struct Brief {
    pub id: u64,
    pub title: String,
    /// All artists, joined with ", ".
    pub artist: String,
    pub artists: Vec<String>,
    pub album: String,
    pub cover: String,
    pub duration: f64,
    pub url: String,
}

impl Brief {
    fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "title": self.title,
            "artist": self.artist,
            "artists": self.artists,
            "album": self.album,
            "duration": self.duration,
            "cover": self.cover,
            "url": self.url,
        })
    }

}

/// What is playing now and what follows.
#[derive(Clone, Default, PartialEq)]
pub struct Song {
    pub now: Brief,
    pub next: Option<Brief>,
}

/// Which parts of the server answer.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Features {
    pub page: bool,
    pub api: bool,
    /// Pages from any site may read the answers (CORS for every origin).
    pub any_origin: bool,
}

impl Features {
    pub fn any(self) -> bool {
        self.page || self.api
    }
}

/// A downloaded cover: the file as TIDAL sent it.
struct Cover {
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Shared {
    song: Option<Song>,
    playing: bool,
    position: f64,
    at: Option<Instant>,
    features: Features,
    /// The cover being fetched or fetched (url, picture once it arrived).
    cover: Option<(String, Option<Cover>)>,
}

/// The running server (or nothing, while the overlay is off).
pub struct Overlay {
    shared: Arc<Mutex<Shared>>,
    server: Option<(u16, bool, Arc<AtomicBool>)>,
    /// Why the last start failed.
    pub error: Option<String>,
}

impl Overlay {
    pub fn new() -> Self {
        Self { shared: Arc::default(), server: None, error: None }
    }

    /// Start, stop or move the server so it matches the setting.
    /// `all_interfaces`: listen on 0.0.0.0 (other devices can connect) instead of 127.0.0.1.
    pub fn apply(&mut self, enabled: bool, port: u16, all_interfaces: bool) {
        let mut restarting = false;
        if let Some((running, wide, stop)) = &self.server {
            if enabled && *running == port && *wide == all_interfaces {
                return;
            }
            stop.store(true, Ordering::Relaxed);
            self.server = None;
            restarting = true;
        }
        if !enabled {
            self.error = None;
            return;
        }
        let host = if all_interfaces { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
        let addr = SocketAddr::from((host, port));
        let mut bound = TcpListener::bind(addr);
        // the old server lets go of its port within a moment
        for _ in 0..4 {
            if !restarting || bound.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(60));
            bound = TcpListener::bind(addr);
        }
        match bound.and_then(|l| l.set_nonblocking(true).map(|()| l)) {
            Ok(listener) => {
                let stop = Arc::new(AtomicBool::new(false));
                let (shared, flag) = (self.shared.clone(), stop.clone());
                std::thread::spawn(move || serve(listener, shared, flag));
                self.server = Some((port, all_interfaces, stop));
                self.error = None;
            }
            Err(e) => self.error = Some(format!("Port {port}: {e}")),
        }
    }

    pub fn set_features(&self, features: Features) {
        if let Ok(mut s) = self.shared.lock() {
            s.features = features;
        }
    }

    pub fn running(&self) -> bool {
        self.server.is_some()
    }

    /// Tell the overlay what plays now (cheap; call every frame).
    pub fn set(&self, song: Option<Song>, playing: bool, position: f64) {
        if self.server.is_none() {
            return;
        }
        if let Ok(mut s) = self.shared.lock() {
            s.song = song;
            s.playing = playing;
            s.position = position;
            s.at = Some(Instant::now());
            let url = s.song.as_ref().map_or_default(|x| x.now.cover.clone());
            if url.is_empty() {
                s.cover = None;
            } else if s.cover.as_ref().map(|(u, _)| u) != Some(&url) {
                s.cover = Some((url.clone(), None));
                let shared = self.shared.clone();
                std::thread::spawn(move || {
                    let image = fetch_cover(&url);
                    if let Ok(mut s) = shared.lock() {
                        if s.cover.as_ref().map(|(u, _)| u) == Some(&url) {
                            s.cover = Some((url, image));
                        }
                    }
                });
            }
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        if let Some((_, _, stop)) = &self.server {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

/// Connections answered at the same time; more are turned away (a flood of connections from the
/// network must not start thousands of threads).
const MAX_CONNECTIONS: usize = 16;

#[allow(clippy::needless_pass_by_value, reason = "the server thread owns what it serves")]
fn serve(listener: TcpListener, shared: Arc<Mutex<Shared>>, stop: Arc<AtomicBool>) {
    let open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    open.fetch_sub(1, Ordering::SeqCst);
                    drop(stream);
                    continue;
                }
                let (shared, open) = (shared.clone(), open.clone());
                std::thread::spawn(move || {
                    let _ = handle(stream, &shared);
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn handle(mut stream: TcpStream, shared: &Mutex<Shared>) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut buf = [0u8; 2048];
    let n = stream.read(&mut buf)?;
    let request = String::from_utf8_lossy(&buf[..n]);
    let mut parts = request.lines().next().unwrap_or("").split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let path = target.split('?').next().unwrap_or("");
    if method != "GET" && method != "HEAD" {
        return respond(&mut stream, "405 Method Not Allowed", "text/plain", "", None);
    }
    let features = shared.lock().map_or_default(|s| s.features);
    let header = |name: &str| {
        request.lines().skip(1).take_while(|l| !l.is_empty()).find_map(|l| {
            let (key, value) = l.split_once(':')?;
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim().to_string())
        })
    };
    // a name that is not an address could point at us through someone else's DNS (rebinding)
    let Some(host) = header("Host").filter(|h| host_allowed(h)) else {
        return respond(&mut stream, "421 Misdirected Request", "text/plain", "use the address, not a name", None);
    };
    let origin = header("Origin");
    let cors = match origin.as_deref() {
        None => None,
        Some(o) if features.any_origin => Some(o.to_string()),
        Some("null") => Some("null".to_string()),
        Some(o) if o.strip_prefix("http://") == Some(host.as_str()) => Some(o.to_string()),
        Some(_) => return respond(&mut stream, "403 Forbidden", "application/json", r#"{"error":"other websites may not read this (see Oxytide's settings)"}"#, None),
    };
    let cors = cors.as_deref();
    let allowed = match path {
        "/" | "/index.html" | "/overlay.json" => features.page,
        p if p.starts_with("/api/") => features.api,
        _ => true,
    };
    if !allowed {
        return respond(&mut stream, "404 Not Found", "application/json", r#"{"error":"switched off in Oxytide's settings"}"#, cors);
    }
    match path {
        "/" | "/index.html" => respond(&mut stream, "200 OK", "text/html; charset=utf-8", PAGE, cors),
        "/overlay.json" | "/api/now" => {
            let body = snapshot(shared).to_string();
            respond(&mut stream, "200 OK", "application/json", &body, cors)
        }
        "/api/cover" => {
            let cover = shared.lock().ok().and_then(|s| s.cover.as_ref().and_then(|(_, c)| c.as_ref().map(|c| c.bytes.clone())));
            match cover {
                Some(bytes) => {
                    let kind = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) { "image/png" } else { "image/jpeg" };
                    respond_bytes(&mut stream, "200 OK", kind, cors, &bytes)
                }
                None => respond(&mut stream, "404 Not Found", "application/json", r#"{"error":"no cover"}"#, cors),
            }
        }
        _ => respond(&mut stream, "404 Not Found", "text/plain", "not found", cors),
    }
}

/// A `Host` the server answers to: `localhost` or an IP address, with or without the port.
fn host_allowed(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        // [v6]:port
        return rest.split_once(']').is_some_and(|(ip, port)| ip.parse::<std::net::Ipv6Addr>().is_ok() && (port.is_empty() || port.strip_prefix(':').is_some_and(|p| p.parse::<u16>().is_ok())));
    } else {
        match host.rsplit_once(':') {
            Some((name, port)) if port.parse::<u16>().is_ok() => name,
            Some(_) => return false,
            None => host,
        }
    };
    name.eq_ignore_ascii_case("localhost") || name.parse::<Ipv4Addr>().is_ok()
}

fn fetch_cover(url: &str) -> Option<Cover> {
    let resp = crate::http::blocking(Duration::from_secs(10)).ok()?.get(url).send().ok()?.error_for_status().ok()?;
    let bytes = crate::http::body_blocking(resp, crate::http::MAX_IMAGE).ok()?;
    // a picture, not an error page
    image::guess_format(&bytes).ok()?;
    Some(Cover { bytes: bytes.clone() })
}

/// Where the song is now: the last reported position plus the time since.
fn position_now(s: &Shared) -> f64 {
    let mut position = s.position;
    if s.playing {
        position += s.at.map_or(0.0, |t| t.elapsed().as_secs_f64());
    }
    position
}

fn snapshot(shared: &Mutex<Shared>) -> serde_json::Value {
    let Ok(s) = shared.lock() else {
        return serde_json::json!({ "active": false, "playing": false, "track": null, "next": null });
    };
    let Some(song) = &s.song else {
        return serde_json::json!({ "active": false, "playing": false, "track": null, "next": null });
    };
    let duration = song.now.duration.max(0.0);
    let position = position_now(&s).min(duration);
    serde_json::json!({
        "active": true,
        "playing": s.playing,
        "position": position,
        "duration": duration,
        "progress": if duration > 0.0 { position / duration } else { 0.0 },
        "track": song.now.json(),
        "next": song.next.as_ref().map(Brief::json),
    })
}

fn respond(stream: &mut TcpStream, status: &str, kind: &str, body: &str, cors: Option<&str>) -> std::io::Result<()> {
    respond_bytes(stream, status, kind, cors, body.as_bytes())
}

/// `cors`: the origin that may read the answer (none: only pages from this server, OBS and tools).
fn respond_bytes(stream: &mut TcpStream, status: &str, kind: &str, cors: Option<&str>, body: &[u8]) -> std::io::Result<()> {
    // the origin came from the request: keep it to one header line
    let cors = cors
        .filter(|o| o.bytes().all(|b| b.is_ascii_graphic())).map_or_else(|| "Vary: Origin\r\n".to_string(), |o| format!("Access-Control-Allow-Origin: {o}\r\nVary: Origin\r\n"));
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n{cors}Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(port: u16, path: &str) -> String {
        raw(port, &format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"))
    }

    fn raw(port: u16, request: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(request.as_bytes()).unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        String::from_utf8_lossy(&out).into_owned()
    }

    fn brief(id: u64, title: &str) -> Brief {
        Brief { id, title: title.into(), artist: "A".into(), artists: vec!["A".into()], duration: 100.0, ..Default::default() }
    }

    #[test]
    fn serves_page_and_api_independently() {
        let mut o = Overlay::new();
        o.set_features(Features { page: true, api: true, any_origin: false });
        o.apply(true, 47231, false);
        assert!(o.running(), "{:?}", o.error);
        assert!(get(47231, "/").contains("<title>"));
        assert!(get(47231, "/api/now").contains("\"active\":false"));
        o.set(Some(Song { now: brief(1, "T"), next: Some(brief(2, "N")) }), false, 12.0);
        let json = get(47231, "/api/now");
        assert!(json.contains("\"title\":\"T\"") && json.contains("\"position\":12.0"), "{json}");
        assert!(json.contains("\"next\":{") && json.contains("\"title\":\"N\"") && json.contains("\"progress\":0.12"), "{json}");
        assert!(get(47231, "/api/cover").starts_with("HTTP/1.1 404"), "no cover without url");
        assert!(get(47231, "/card.rgba").starts_with("HTTP/1.1 404"), "the recorder card is gone");
        assert!(get(47231, "/nope").starts_with("HTTP/1.1 404"));

        o.set_features(Features { page: false, api: true, any_origin: false });
        assert!(get(47231, "/").contains("switched off"));
        assert!(get(47231, "/overlay.json").contains("switched off"));
        assert!(get(47231, "/api/now").contains("\"title\":\"T\""));
        o.set_features(Features { page: true, api: false, any_origin: false });
        assert!(get(47231, "/api/now").contains("switched off"));
        assert!(get(47231, "/overlay.json").contains("\"title\":\"T\""));

        o.apply(false, 47231, false);
        std::thread::sleep(Duration::from_millis(300));
        assert!(TcpStream::connect(("127.0.0.1", 47231)).is_err());
    }

    #[test]
    #[ignore = "needs the network"]
    fn serves_the_cover() {
        let mut o = Overlay::new();
        o.set_features(Features { page: false, api: true, any_origin: false });
        o.apply(true, 47232, false);
        let mut b = brief(1, "T");
        b.cover = "https://resources.tidal.com/images/bdc3106f/c00d/4ff6/8df2/7139ec2ca491/320x320.jpg".into();
        o.set(Some(Song { now: b, next: None }), true, 0.0);
        for _ in 0..40 {
            if get(47232, "/api/cover").starts_with("HTTP/1.1 200") {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        panic!("no cover");
    }

    #[test]
    fn listens_on_all_interfaces_only_when_asked() {
        // this computer's address on the network (skip where there is none)
        let lan = std::net::UdpSocket::bind("0.0.0.0:0")
            .and_then(|u| u.connect("192.0.2.1:9").map(|()| u))
            .and_then(|u| u.local_addr())
            .map(|a| a.ip());
        let Ok(lan) = lan.map(|ip| ip.to_string()) else { return };
        if lan.starts_with("127.") {
            return;
        }
        let mut o = Overlay::new();
        o.set_features(Features { page: true, api: false, any_origin: false });
        o.apply(true, 47233, false);
        assert!(TcpStream::connect((lan.as_str(), 47233)).is_err(), "closed to the network by default");
        o.apply(true, 47233, true);
        assert!(TcpStream::connect((lan.as_str(), 47233)).is_ok(), "open on {lan}");
        assert!(TcpStream::connect(("127.0.0.1", 47233)).is_ok());
    }

    #[test]
    fn only_addresses_are_accepted_as_host() {
        for ok in ["127.0.0.1:4723", "localhost:4723", "LOCALHOST", "192.168.1.20:4723", "[::1]:4723", "[::1]"] {
            assert!(host_allowed(ok), "{ok}");
        }
        for bad in ["evil.example:4723", "evil.example", "127.0.0.1.nip.io:4723", "localhost:x", "", "[::1]x", "[evil]:1"] {
            assert!(!host_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn other_websites_may_not_read_the_api() {
        let mut o = Overlay::new();
        o.set_features(Features { page: true, api: true, any_origin: false });
        o.apply(true, 47234, false);
        let ask = |host: &str, origin: Option<&str>| {
            let origin = origin.map_or_else(String::new, |o| format!("Origin: {o}\r\n"));
            raw(47234, &format!("GET /api/now HTTP/1.1\r\nHost: {host}\r\n{origin}\r\n"))
        };
        // OBS, curl: no origin, no CORS header needed
        let plain = ask("127.0.0.1:47234", None);
        assert!(plain.starts_with("HTTP/1.1 200") && !plain.contains("Access-Control-Allow-Origin"), "{plain}");
        // the overlay page itself and local files
        assert!(ask("127.0.0.1:47234", Some("http://127.0.0.1:47234")).contains("Access-Control-Allow-Origin: http://127.0.0.1:47234"));
        assert!(ask("127.0.0.1:47234", Some("null")).contains("Access-Control-Allow-Origin: null"));
        // another site, and DNS rebinding
        assert!(ask("127.0.0.1:47234", Some("https://evil.example")).starts_with("HTTP/1.1 403"));
        assert!(ask("evil.example:47234", Some("http://evil.example:47234")).starts_with("HTTP/1.1 421"));
        assert!(raw(47234, "GET /api/now HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 421"), "no Host");
        // switched on in the settings
        o.set_features(Features { page: true, api: true, any_origin: true });
        assert!(ask("127.0.0.1:47234", Some("https://widgets.example")).contains("Access-Control-Allow-Origin: https://widgets.example"));
        assert!(ask("evil.example:47234", None).starts_with("HTTP/1.1 421"), "rebinding stays refused");
        o.apply(false, 47234, false);
    }
}

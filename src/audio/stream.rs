//! The bytes of a track while they arrive: a window of at most `AHEAD` bytes before and `BEHIND`
//! bytes after the place the decoder reads, filled by a download task.
//!
//! A single file is fetched with HTTP range requests, so a read far away (a seek) starts a new
//! request there instead of downloading everything in between. The segments of a DASH stream are
//! fetched one after the other as one sequence of bytes; jumping in it is done by the deck, which
//! starts again at the segment it needs.

use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use tokio::sync::Notify;

/// Bytes kept ahead of the reader: about 20 s of hi-res FLAC, more of everything else.
pub const AHEAD: usize = 4 * 1024 * 1024;
/// Bytes kept behind the reader, for decoders that look back a little.
pub const BEHIND: usize = 1024 * 1024;
/// A reader waits this long for bytes that do not come before giving up.
const STALL: Duration = Duration::from_secs(30);
/// Connection failures in a row before the download gives up.
const RETRIES: u32 = 4;

/// What to fetch.
#[derive(Clone, Debug)]
pub enum Plan {
    /// One file, with range requests.
    File(String),
    /// These addresses one after the other (no jumping around).
    Sequence(Vec<String>),
}

#[derive(Default)]
struct State {
    /// Where `buf` begins in the stream.
    base: u64,
    buf: VecDeque<u8>,
    /// Where the reader is.
    read_pos: u64,
    /// The reader wants bytes from here, outside the window: start again there.
    want: Option<u64>,
    /// Length of the whole stream, once known.
    len: Option<u64>,
    /// Everything up to the end has arrived.
    done: bool,
    error: Option<String>,
}

impl State {
    fn end(&self) -> u64 {
        self.base + self.buf.len() as u64
    }
}

struct Shared {
    state: Mutex<State>,
    /// Signalled when bytes arrive (or the download ends).
    arrived: Condvar,
    /// Signalled when the reader moved on or wants something else.
    moved: Notify,
    cancel: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The runtime all track downloads run on: one thread, however many decks there are.
fn runtime() -> Option<&'static tokio::runtime::Runtime> {
    static RT: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("oxytide-fetch")
            .enable_all()
            .build()
            .map_err(|e| log::error!("no download runtime: {e}"))
            .ok()
    })
    .as_ref()
}

fn client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .user_agent(crate::http::USER_AGENT)
                .connect_timeout(Duration::from_secs(10))
                // no limit for the whole answer (a paused track holds it open), but for each read
                .read_timeout(Duration::from_secs(20))
                // a connection to the CDN costs about half a second to open: keep it for a while
                .pool_idle_timeout(Duration::from_secs(600))
                .http2_keep_alive_interval(Duration::from_secs(30))
                .http2_keep_alive_timeout(Duration::from_secs(10))
                .http2_keep_alive_while_idle(true)
                .https_only(!cfg!(debug_assertions))
                .redirect(reqwest::redirect::Policy::limited(3))
                .build()
                .map_err(|e| log::error!("no HTTP client for streams: {e}"))
                .ok()
        })
        .as_ref()
}

/// Open a connection to where a track's bytes come from before it plays: the handshake with the
/// CDN (about half a second when cold) is then done when the track starts. Asks for one byte.
pub fn warm(url: &str) {
    let (Some(rt), Some(client)) = (runtime(), client()) else { return };
    let request = client.get(url).header(reqwest::header::RANGE, "bytes=0-0");
    rt.spawn(async move {
        let began = std::time::Instant::now();
        match request.send().await {
            Ok(resp) => {
                let _ = resp.bytes().await;
                log::debug!("connection to the stream ready in {:?}", began.elapsed());
            }
            Err(e) => log::debug!("could not warm the stream: {}", crate::http::redact(&e.to_string())),
        }
    });
}

/// Reads a track's bytes for the decoder; dropping it ends the download.
pub struct StreamReader {
    shared: Arc<Shared>,
    pos: u64,
    seekable: bool,
}

impl StreamReader {
    /// Start downloading; `ready` waits for the first answer.
    pub fn start(plan: Plan) -> Self {
        let shared = Arc::new(Shared { state: Mutex::default(), arrived: Condvar::new(), moved: Notify::new(), cancel: AtomicBool::new(false) });
        let seekable = matches!(plan, Plan::File(_));
        let checked = match &plan {
            Plan::File(url) => std::slice::from_ref(url),
            Plan::Sequence(urls) => urls.as_slice(),
        }
        .iter()
        .try_for_each(|url| crate::manifest::check_url(url).map_err(|e| e.to_string()));
        let started = checked.and_then(|()| {
            let rt = runtime().ok_or("no download runtime")?;
            let http = client().ok_or("no HTTP client")?.clone();
            rt.spawn(download(http, plan, shared.clone()));
            Ok::<(), String>(())
        });
        if let Err(e) = started {
            shared.lock().error = Some(e);
        }
        Self { shared, pos: 0, seekable }
    }

    /// Wait for the first answer: for a file, it gives the length (and with it, seeking).
    pub fn ready(&self) -> io::Result<()> {
        let state = self.wait(|s| s.len.is_some() || s.done || s.error.is_some() || !s.buf.is_empty())?;
        match &state.error {
            Some(e) => Err(io::Error::other(e.clone())),
            None => Ok(()),
        }
    }

    /// Start downloading and wait for the first answer.
    #[cfg(test)]
    pub fn open(plan: Plan) -> io::Result<Self> {
        let reader = Self::start(plan);
        reader.ready()?;
        Ok(reader)
    }

    /// Wait until `ready` holds, the download failed, or it was stopped.
    fn wait(&self, ready: impl Fn(&State) -> bool) -> io::Result<MutexGuard<'_, State>> {
        wait(&self.shared, ready)
    }

    /// Stop the download (also from another thread, through a clone of the handle).
    pub fn stopper(&self) -> Stopper {
        Stopper(self.shared.clone())
    }
}

/// Wait until `ready` holds, the download failed, or it was stopped.
fn wait(shared: &Shared, ready: impl Fn(&State) -> bool) -> io::Result<MutexGuard<'_, State>> {
    let mut state = shared.lock();
    // stalled means no bytes for a while, however often the reader was woken meanwhile
    let progress = |s: &State| (s.base, s.end(), s.done);
    let mut seen = progress(&state);
    let mut since = std::time::Instant::now();
    while !ready(&state) {
        if shared.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        if let Some(e) = &state.error {
            return Err(io::Error::other(e.clone()));
        }
        if progress(&state) != seen {
            seen = progress(&state);
            since = std::time::Instant::now();
        }
        if since.elapsed() >= STALL {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the stream stalled"));
        }
        state = shared.arrived.wait_timeout(state, Duration::from_millis(100)).unwrap_or_else(std::sync::PoisonError::into_inner).0;
    }
    Ok(state)
}

/// Ends a download and wakes its reader.
#[derive(Clone)]
pub struct Stopper(Arc<Shared>);

impl Stopper {
    pub fn stop(&self) {
        self.0.cancel.store(true, Ordering::Relaxed);
        self.0.moved.notify_one();
        self.0.arrived.notify_all();
    }
}

impl Drop for StreamReader {
    fn drop(&mut self) {
        self.stopper().stop();
    }
}

impl Read for StreamReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let pos = self.pos;
        let mut asked = false;
        let mut state = self.shared.lock();
        loop {
            if state.len.is_some_and(|len| pos >= len) {
                return Ok(0);
            }
            let (base, end) = (state.base, state.end());
            if pos >= base && pos < end {
                break;
            }
            if state.done && pos >= end && state.want.is_none() && asked {
                return Ok(0);
            }
            if !asked {
                // the download goes on from where the reader is now; far from what is there (or
                // coming soon), it starts again from here
                state.read_pos = pos;
                let coming = pos >= base && pos <= end + AHEAD as u64;
                if !coming || (state.done && pos >= end) {
                    if !self.seekable {
                        if state.done {
                            return Ok(0);
                        }
                        return Err(io::Error::new(io::ErrorKind::Unsupported, "cannot jump in this stream"));
                    }
                    state.want = Some(pos);
                }
                asked = true;
                self.shared.moved.notify_one();
            }
            drop(state);
            state = wait(&self.shared, |s| {
                s.error.is_some() || (s.want.is_none() && ((pos >= s.base && pos < s.end()) || s.done || s.len.is_some_and(|l| pos >= l)))
            })?;
        }
        let offset = (pos - state.base) as usize;
        let (a, b) = state.buf.as_slices();
        let n = if offset < a.len() {
            let n = out.len().min(a.len() - offset);
            out[..n].copy_from_slice(&a[offset..offset + n]);
            n
        } else {
            let o = offset - a.len();
            let n = out.len().min(b.len() - o);
            out[..n].copy_from_slice(&b[o..o + n]);
            n
        };
        self.pos += n as u64;
        state.read_pos = self.pos;
        drop(state);
        self.shared.moved.notify_one();
        Ok(n)
    }
}

impl Seek for StreamReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let len = self.shared.lock().len;
        let target = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => len.and_then(|l| l.checked_add_signed(d)),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek outside the stream"))?;
        if target != self.pos && !self.seekable && target < self.shared.lock().base {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "cannot jump back in this stream"));
        }
        self.pos = target;
        Ok(target)
    }
}

impl symphonia::core::io::MediaSource for StreamReader {
    fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn byte_len(&self) -> Option<u64> {
        if self.seekable { self.shared.lock().len } else { None }
    }
}

/// Fetch `plan` into the shared window until it is all there, stopped, or failed for good.
async fn download(http: reqwest::Client, plan: Plan, shared: Arc<Shared>) {
    let result = match plan {
        Plan::File(url) => fetch_file(&http, &url, &shared).await,
        Plan::Sequence(urls) => fetch_sequence(&http, &urls, &shared).await,
    };
    let mut state = shared.lock();
    match result {
        Ok(()) => state.done = true,
        Err(e) if shared.cancel.load(Ordering::Relaxed) => log::debug!("download stopped: {e}"),
        Err(e) => {
            let e = crate::http::redact(&e);
            log::warn!("stream download failed: {e}");
            state.error = Some(e);
        }
    }
    drop(state);
    shared.arrived.notify_all();
}

/// What a response chunk loop ended with.
enum Pass {
    /// The answer is over.
    End,
    /// The reader wants another place: request again from there.
    Restart,
}

/// Feed one answer's body into the window, keeping its size in bounds.
async fn pump(resp: &mut reqwest::Response, shared: &Shared, mut skip: u64) -> Result<Pass, String> {
    loop {
        // wait while the window ahead is full
        loop {
            let notified = shared.moved.notified();
            {
                let state = shared.lock();
                if shared.cancel.load(Ordering::Relaxed) {
                    return Err("stopped".into());
                }
                if state.want.is_some() {
                    return Ok(Pass::Restart);
                }
                if state.end() < state.read_pos + AHEAD as u64 {
                    break;
                }
            }
            notified.await;
        }
        let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? else { return Ok(Pass::End) };
        let mut chunk = &chunk[..];
        if skip > 0 {
            // a server that ignored the range: drop what comes before it
            let n = skip.min(chunk.len() as u64) as usize;
            chunk = &chunk[n..];
            skip -= n as u64;
        }
        let mut state = shared.lock();
        if state.want.is_some() {
            return Ok(Pass::Restart);
        }
        state.buf.extend(chunk);
        // forget what lies well behind the reader
        let keep_from = state.read_pos.saturating_sub(BEHIND as u64);
        if keep_from > state.base {
            let drop_n = ((keep_from - state.base) as usize).min(state.buf.len());
            state.buf.drain(..drop_n);
            state.base += drop_n as u64;
        }
        drop(state);
        shared.arrived.notify_all();
    }
}

async fn fetch_file(http: &reqwest::Client, url: &str, shared: &Shared) -> Result<(), String> {
    let mut failures = 0;
    loop {
        let from = {
            let mut state = shared.lock();
            if let Some(want) = state.want.take() {
                state.base = want;
                state.buf.clear();
                state.done = false;
            }
            let all_there = state.len.is_some_and(|l| state.end() >= l);
            state.done = all_there;
            (!all_there).then(|| state.end())
        };
        let Some(from) = from else {
            // all there: wait in case the reader goes back to a part already forgotten
            shared.arrived.notify_all();
            loop {
                let notified = shared.moved.notified();
                if shared.cancel.load(Ordering::Relaxed) {
                    return Err("stopped".into());
                }
                if shared.lock().want.is_some() {
                    break;
                }
                notified.await;
            }
            continue;
        };
        let asked = std::time::Instant::now();
        let resp = http.get(url).header(reqwest::header::RANGE, format!("bytes={from}-")).send().await;
        log::debug!("range from {from}: answer after {:?}", asked.elapsed());
        let mut resp = match resp {
            Ok(r) if r.status().is_success() => r,
            Ok(r) if r.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE => {
                // past the end: that is where the stream ends
                set_len_to_end(shared);
                continue;
            }
            Ok(r) => return Err(format!("the stream answered with {}", r.status())),
            Err(e) => {
                failures += 1;
                if failures > RETRIES {
                    return Err(e.without_url().to_string());
                }
                tokio::time::sleep(Duration::from_millis(250 << failures)).await;
                continue;
            }
        };
        let partial = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        let len = if partial {
            resp.headers().get(reqwest::header::CONTENT_RANGE).and_then(|v| v.to_str().ok()).and_then(|v| v.rsplit('/').next()).and_then(|v| v.parse().ok())
        } else {
            resp.content_length()
        };
        {
            let mut state = shared.lock();
            if len.is_some() {
                state.len = len;
            }
        }
        shared.arrived.notify_all();
        let skip = if partial { 0 } else { from };
        match pump(&mut resp, shared, skip).await {
            Ok(Pass::Restart) => failures = 0,
            // all there now, or the server closed early (a long pause): the loop decides
            Ok(Pass::End) => set_len_to_end(shared),
            Err(e) if shared.cancel.load(Ordering::Relaxed) => return Err(e),
            Err(e) => {
                failures += 1;
                if failures > RETRIES {
                    return Err(e);
                }
                log::debug!("stream interrupted ({e}), going on");
            }
        }
    }
}

/// Without a length from the server, the stream ends where the bytes ended.
fn set_len_to_end(shared: &Shared) {
    let mut state = shared.lock();
    if state.len.is_none() {
        let end = state.end();
        state.len = Some(end);
    }
}

async fn fetch_sequence(http: &reqwest::Client, urls: &[String], shared: &Shared) -> Result<(), String> {
    for url in urls {
        let mut failures = 0;
        // a segment that breaks off is fetched again from where it stopped
        let mut got: u64 = 0;
        loop {
            let mut req = http.get(url);
            if got > 0 {
                req = req.header(reqwest::header::RANGE, format!("bytes={got}-"));
            }
            let result = match req.send().await {
                Ok(mut r) if r.status().is_success() => {
                    let skip = if got > 0 && r.status() != reqwest::StatusCode::PARTIAL_CONTENT { got } else { 0 };
                    let before = shared.lock().end();
                    let pass = pump(&mut r, shared, skip).await;
                    got += shared.lock().end() - before;
                    pass
                }
                Ok(r) => return Err(format!("the stream answered with {}", r.status())),
                Err(e) => Err(e.without_url().to_string()),
            };
            match result {
                Ok(Pass::End) => break,
                Ok(Pass::Restart) => return Err("cannot jump in this stream".into()),
                Err(e) if shared.cancel.load(Ordering::Relaxed) => return Err(e),
                Err(e) => {
                    failures += 1;
                    if failures > RETRIES {
                        return Err(e);
                    }
                    tokio::time::sleep(Duration::from_millis(250 << failures)).await;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write;

    /// A tiny HTTP server for tests: serves `data` with range support, `delay` per 16 KiB.
    pub fn serve(data: Arc<Vec<u8>>, ranges: bool) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/t", listener.local_addr().unwrap().port());
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let data = data.clone();
                count.fetch_add(1, Ordering::Relaxed);
                std::thread::spawn(move || {
                    let mut req = Vec::new();
                    let mut b = [0u8; 1];
                    while !req.ends_with(b"\r\n\r\n") && s.read(&mut b).is_ok_and(|n| n == 1) {
                        req.push(b[0]);
                    }
                    let text = String::from_utf8_lossy(&req).to_lowercase();
                    let from: usize = text.split("range: bytes=").nth(1).and_then(|r| r.split('-').next()?.trim().parse().ok()).unwrap_or(0);
                    let head = if ranges && from > 0 {
                        format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {from}-{}/{}\r\nConnection: close\r\n\r\n", data.len() - from, data.len() - 1, data.len())
                    } else {
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len())
                    };
                    let body = if ranges { &data[from..] } else { &data[..] };
                    let _ = s.write_all(head.as_bytes());
                    for chunk in body.chunks(16 * 1024) {
                        if s.write_all(chunk).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (url, requests)
    }

    fn data(n: usize) -> Arc<Vec<u8>> {
        Arc::new((0..n).map(|i| (i % 251) as u8).collect())
    }

    #[test]
    fn reads_a_file_seeks_far_and_keeps_the_window_small() {
        let d = data(12 * 1024 * 1024);
        for ranges in [true, false] {
            let (url, requests) = serve(d.clone(), ranges);
            let mut r = StreamReader::open(Plan::File(url)).unwrap();
            assert_eq!(symphonia::core::io::MediaSource::byte_len(&r), Some(d.len() as u64));
            let mut buf = vec![0u8; 100_000];
            r.read_exact(&mut buf).unwrap();
            assert_eq!(buf[..], d[..100_000]);
            // far ahead: a new request there (or, without ranges, skipping to it)
            r.seek(SeekFrom::Start(10 * 1024 * 1024)).unwrap();
            r.read_exact(&mut buf).unwrap();
            assert_eq!(buf[..], d[10 * 1024 * 1024..10 * 1024 * 1024 + 100_000]);
            assert!(requests.load(Ordering::Relaxed) >= 2);
            // back to the start
            r.seek(SeekFrom::Start(5)).unwrap();
            r.read_exact(&mut buf[..10]).unwrap();
            assert_eq!(buf[..10], d[5..15]);
            // the window never holds much more than it should
            std::thread::sleep(Duration::from_millis(300));
            assert!(r.shared.lock().buf.len() <= AHEAD + BEHIND + 64 * 1024 + 16 * 1024);
            // to the end
            r.seek(SeekFrom::End(-3)).unwrap();
            let mut tail = Vec::new();
            r.read_to_end(&mut tail).unwrap();
            assert_eq!(tail[..], d[d.len() - 3..]);
        }
    }

    #[test]
    fn reads_segments_in_order() {
        let d = data(300_000);
        let (url, _) = serve(d.clone(), true);
        let mut r = StreamReader::open(Plan::Sequence(vec![url.clone(), url.clone(), url])).unwrap();
        let mut all = Vec::new();
        r.read_to_end(&mut all).unwrap();
        assert_eq!(all.len(), 3 * d.len());
        assert_eq!(all[d.len()..2 * d.len()], d[..]);

    }

    #[test]
    fn a_dead_server_ends_the_read_with_an_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/x", listener.local_addr().unwrap().port());
        drop(listener);
        assert!(StreamReader::open(Plan::File(url)).is_err());
    }
}

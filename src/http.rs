//! HTTP for every part of the app: clients that only speak HTTPS and follow few redirects, and
//! reading answers with an upper bound, so a broken or hostile server cannot fill the memory.

use std::time::Duration;

use anyhow::{bail, Context, Result};

pub const USER_AGENT: &str = concat!("oxytide/", env!("CARGO_PKG_VERSION"));
/// Redirects followed at most.
const MAX_REDIRECTS: usize = 3;

/// The biggest JSON answer of TIDAL's API (a page of 100 tracks is about 300 kB).
pub const MAX_API: usize = 16 * 1024 * 1024;
/// A web page read for a link or a Spotify playlist.
pub const MAX_PAGE: usize = 8 * 1024 * 1024;
/// A cover or an artist picture.
pub const MAX_IMAGE: usize = 16 * 1024 * 1024;
/// An animated cover (a few seconds of H.264).
pub const MAX_VIDEO: usize = 64 * 1024 * 1024;

/// Debug builds also talk to test servers on this machine over plain HTTP.
fn https_only() -> bool {
    !cfg!(debug_assertions)
}

pub fn client(timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .timeout(timeout)
        // the next click should not wait for a new connection to TIDAL
        .pool_idle_timeout(Duration::from_secs(600))
        .http2_keep_alive_interval(Duration::from_secs(30))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(true)
        .https_only(https_only())
        .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
        .build()
        .context("building HTTP client")
}

pub fn blocking(timeout: Duration) -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .timeout(timeout)
        .https_only(https_only())
        .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
        .build()
        .context("building HTTP client")
}

/// The whole body of an answer, at most `max` bytes.
pub async fn body(mut resp: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    if resp.content_length().is_some_and(|n| n > max as u64) {
        bail!("answer too large");
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.context("reading the answer")? {
        if out.len() + chunk.len() > max {
            bail!("answer too large");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// The body as text (invalid UTF-8 replaced).
pub async fn text(resp: reqwest::Response, max: usize) -> Result<String> {
    Ok(String::from_utf8_lossy(&body(resp, max).await?).into_owned())
}

/// The body parsed as JSON.
pub async fn json<T: serde::de::DeserializeOwned>(resp: reqwest::Response, max: usize) -> Result<T> {
    serde_json::from_slice(&body(resp, max).await?).context("invalid JSON answer")
}

/// The whole body of a blocking answer, at most `max` bytes.
pub fn body_blocking(resp: reqwest::blocking::Response, max: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    if resp.content_length().is_some_and(|n| n > max as u64) {
        bail!("answer too large");
    }
    let mut out = Vec::new();
    resp.take(max as u64 + 1).read_to_end(&mut out).context("reading the answer")?;
    if out.len() > max {
        bail!("answer too large");
    }
    Ok(out)
}

/// `text` with every web address in it cut down to its host: signed stream addresses carry their
/// access token in the query or the path, and error messages (which end up in the log and on
/// screen) quote them.
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("http://").into_iter().chain(rest.find("https://")).min() {
        out.push_str(&rest[..start]);
        let url = &rest[start..];
        let end = url.find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '>' | ',')).unwrap_or(url.len());
        let (address, after) = url.split_at(end);
        // scheme and host only: signed stream addresses carry tokens in the path, too
        let scheme_end = address.find("://").map_or(0, |i| i + 3);
        let host_end = address[scheme_end..].find(['/', '?', '#']).map_or(address.len(), |i| scheme_end + i);
        out.push_str(&address[..host_end]);
        if host_end < address.len() {
            out.push_str("/…");
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// An error as text that is safe to log and show (see `redact`).
pub fn describe(error: &anyhow::Error) -> String {
    redact(&format!("{error:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_cut_to_their_host_in_messages() {
        assert_eq!(
            redact("error sending request for url (https://sp.audio.tidal.com/x/1.mp4?token=SECRET&e=1): timed out"),
            "error sending request for url (https://sp.audio.tidal.com/…): timed out"
        );
        assert_eq!(redact("a http://h/p?q=1 and https://k b"), "a http://h/… and https://k b");
        assert_eq!(redact("https://sp-ad-fa.audio.tidal.com/mediatracks/GigIAxSECRETTOKEN/0.mp4"), "https://sp-ad-fa.audio.tidal.com/…");
        assert_eq!(redact("no address"), "no address");
        assert_eq!(redact("https://h?x"), "https://h/…");
    }

    #[test]
    fn answers_are_read_up_to_the_limit_only() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for size in [100usize, 5000] {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                // no Content-Length: the limit must hold while reading
                let _ = write!(s, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{}", "x".repeat(size));
            }
        });
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let c = client(Duration::from_secs(5)).unwrap();
            let url = format!("http://127.0.0.1:{port}/");
            assert_eq!(body(c.get(&url).send().await.unwrap(), 1000).await.unwrap().len(), 100);
            assert!(body(c.get(&url).send().await.unwrap(), 1000).await.is_err());
        });
        server.join().unwrap();
    }
}

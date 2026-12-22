//! Update check and self-update from the GitHub releases of oxytide.
//!
//! The newest release is compared with the running version; installing
//! downloads the matching file, verifies its SHA-256 (when GitHub gives one)
//! and replaces the running program. Windows can't overwrite a running exe,
//! but it can rename it, so the old file is moved aside first. On macOS the
//! whole app bundle is replaced, from a zip of it.

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

const REPO: &str = "wildesPepega/oxytide";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct Asset {
    pub url: String,
    pub size: u64,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Release {
    pub version: String,
    pub notes: String,
    pub page: String,
    /// The file for this platform, if the release has one.
    pub asset: Option<Asset>,
}

pub enum UpdateEv {
    /// `manual`: the user asked, so "up to date" is worth saying.
    Checked { manual: bool, result: std::result::Result<Option<Release>, String> },
    Progress(f32),
    Installed,
    InstallFailed(String),
}

pub struct Updater {
    tx: Sender<UpdateEv>,
    rx: Receiver<UpdateEv>,
}

impl Updater {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self { tx, rx }
    }

    pub fn poll(&self) -> Vec<UpdateEv> {
        self.rx.try_iter().collect()
    }

    pub fn check(&self, manual: bool) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = latest().map_err(|e| format!("{e:#}"));
            let _ = tx.send(UpdateEv::Checked { manual, result });
            crate::wake::wake();
        });
    }

    pub fn install(&self, asset: Asset) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = download(&asset, |p| {
                let _ = tx.send(UpdateEv::Progress(p));
                crate::wake::wake();
            })
            .and_then(|bytes| replace_running(&bytes));
            let _ = tx.send(match result {
                Ok(()) => UpdateEv::Installed,
                Err(e) => UpdateEv::InstallFailed(format!("{e:#}")),
            });
            crate::wake::wake();
        });
    }
}

/// The only hosts updates come from (GitHub's API, its release pages and their file storage).
const HOSTS: [&str; 4] = ["api.github.com", "github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];

fn from_github(url: &reqwest::Url) -> bool {
    url.scheme() == "https" && url.host_str().is_some_and(|h| HOSTS.contains(&h))
}

fn client() -> Result<reqwest::blocking::Client> {
    // HTTPS only, at most three redirects, and each of them to GitHub
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 3 {
            attempt.error("too many redirects")
        } else if from_github(attempt.url()) {
            attempt.follow()
        } else {
            attempt.error("redirect away from GitHub")
        }
    });
    Ok(reqwest::blocking::Client::builder()
        .user_agent(crate::http::USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(600))
        .https_only(true)
        .redirect(policy)
        .build()?)
}

/// `Some(release)` when GitHub has a newer one than this version.
fn latest() -> Result<Option<Release>> {
    let resp = client()?
        .get(format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .send()
        .context("Could not reach GitHub")?;
    if !resp.status().is_success() {
        bail!("GitHub answered with {}", resp.status());
    }
    let body = crate::http::body_blocking(resp, crate::http::MAX_API)?;
    parse_release(&serde_json::from_slice::<Value>(&body).context("GitHub's answer is not JSON")?)
}

fn parse_release(v: &Value) -> Result<Option<Release>> {
    let tag = v.get("tag_name").and_then(Value::as_str).ok_or_else(|| anyhow!("no release found"))?;
    let version = tag.trim_start_matches('v').to_string();
    if !is_newer(&version, VERSION) {
        return Ok(None);
    }
    let wanted = asset_name();
    let asset = v
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|list| list.iter().find(|a| a.get("name").and_then(Value::as_str) == wanted))
        .and_then(|a| {
            Some(Asset {
                url: a.get("browser_download_url")?.as_str()?.to_string(),
                size: a.get("size").and_then(Value::as_u64).unwrap_or(0),
                sha256: a
                    .get("digest")
                    .and_then(Value::as_str)
                    .and_then(|d| d.strip_prefix("sha256:"))
                    .map(str::to_lowercase),
            })
        });
    Ok(Some(Release {
        version,
        notes: v.get("body").and_then(Value::as_str).unwrap_or("").trim().to_string(),
        page: v.get("html_url").and_then(Value::as_str).unwrap_or("").to_string(),
        asset,
    }))
}

/// "0.3.1" > "0.3.0"; anything after a `-` (pre-release) is ignored.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        v.trim_start_matches('v')
            .split('-')
            .next()
            .unwrap_or("")
            .split('.')
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    let (a, b) = (parse(candidate), parse(current));
    (0..a.len().max(b.len())).map(|i| (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0))).find(|(x, y)| x != y).is_some_and(|(x, y)| x > y)
}

/// The release file that fits this installation.
fn asset_name() -> Option<&'static str> {
    if cfg!(target_os = "windows") {
        Some("oxytide-windows-x86_64.exe")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(if std::env::var_os("APPIMAGE").is_some() { "oxytide-x86_64.AppImage" } else { "oxytide-linux-x86_64" })
    } else if cfg!(target_os = "macos") && app_bundle().is_some() {
        Some("oxytide-macos-universal.zip")
    } else {
        None
    }
}

/// The `Oxytide.app` this program runs from (macOS).
fn app_bundle() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    bundle_of(&crate::desktop::current_exe()?)
}

/// `…/Oxytide.app` for `…/Oxytide.app/Contents/MacOS/oxytide`.
fn bundle_of(exe: &std::path::Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let inside = macos.file_name()? == "MacOS" && contents.file_name()? == "Contents";
    (inside && bundle.extension().is_some_and(|e| e == "app")).then(|| bundle.to_path_buf())
}

/// What gets replaced: the app bundle, the `AppImage` itself, or the program.
fn target_path() -> Result<PathBuf> {
    if let Some(bundle) = app_bundle() {
        return Ok(bundle);
    }
    match std::env::var_os("APPIMAGE") {
        Some(p) if cfg!(target_os = "linux") => Ok(PathBuf::from(p)),
        _ => crate::desktop::current_exe().context("Could not locate the running program"),
    }
}

/// Why this installation can't update itself (`None` if it can).
pub fn cannot_self_update() -> Option<String> {
    asset_name()?;
    let target = match target_path() {
        Ok(t) => t,
        Err(e) => return Some(format!("{e:#}")),
    };
    let dir = target.parent()?;
    let probe = dir.join(".oxytide-write-test");
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            None
        }
        Err(_) => Some(format!("{} is not writable (installed by a package manager?)", dir.display())),
    }
}

pub fn supported() -> bool {
    asset_name().is_some()
}

/// The program is some tens of MB; anything far larger is not it (and must not fill the memory).
const MAX_BYTES: u64 = 512 * 1024 * 1024;

fn download(asset: &Asset, progress: impl Fn(f32)) -> Result<Vec<u8>> {
    // only ever fetch from GitHub, and only what can be checked
    if !reqwest::Url::parse(&asset.url).is_ok_and(|u| from_github(&u)) {
        bail!("Unexpected download address");
    }
    let Some(expected) = asset.sha256.as_deref().filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit())) else {
        bail!("GitHub gives no checksum for this download; install the update by hand");
    };
    let mut resp = client()?.get(&asset.url).send().context("Download failed")?;
    if !resp.status().is_success() {
        bail!("Download failed ({})", resp.status());
    }
    let total = resp.content_length().unwrap_or(asset.size).max(1);
    if total > MAX_BYTES || asset.size > MAX_BYTES {
        bail!("The download is unexpectedly large");
    }
    let mut bytes = Vec::with_capacity(total as usize);
    let mut buf = vec![0u8; 64 * 1024];
    let mut last = 0.0f32;
    loop {
        let n = resp.read(&mut buf).context("Download interrupted")?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
        if bytes.len() as u64 > MAX_BYTES {
            bail!("The download is unexpectedly large");
        }
        let p = (bytes.len() as f32 / total as f32).min(1.0);
        if p - last >= 0.01 {
            last = p;
            progress(p);
        }
    }
    if asset.size > 0 && bytes.len() as u64 != asset.size {
        bail!("The download is incomplete");
    }
    let actual = Sha256::digest(&bytes).iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    });
    if actual != expected {
        bail!("The download is corrupt (checksum mismatch)");
    }
    Ok(bytes)
}

#[cfg(not(target_os = "macos"))]
fn replace_running(bytes: &[u8]) -> Result<()> {
    // a program, not an error page
    let magic_ok = bytes.starts_with(b"\x7fELF") || bytes.starts_with(b"MZ");
    if bytes.len() < 1_000_000 || !magic_ok {
        bail!("The downloaded file is not a program");
    }
    let target = target_path()?;
    let dir = target.parent().ok_or_else(|| anyhow!("no folder"))?;
    let tmp = dir.join(".oxytide-update.tmp");
    // a fresh file, never one that is already there (or a link someone put in its place)
    let _ = std::fs::remove_file(&tmp);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all()))
        .with_context(|| format!("Could not write to {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        // replacing the file by name works while it runs
        std::fs::rename(&tmp, &target).context("Could not replace the program")?;
    }
    #[cfg(windows)]
    {
        let old = old_path(&target);
        let _ = std::fs::remove_file(&old);
        std::fs::rename(&target, &old).context("Could not move the old program aside")?;
        if let Err(e) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::rename(&old, &target);
            return Err(anyhow!(e).context("Could not put the new program in place"));
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn replace_running(bytes: &[u8]) -> Result<()> {
    if bytes.len() < 1_000_000 {
        bail!("The downloaded file is not a zip of the app");
    }
    replace_bundle(&target_path()?, bytes)
}

/// Unpack the zip of `Oxytide.app` next to the bundle `target` and swap the two. The running
/// program keeps its files while its bundle is moved and deleted.
#[cfg(target_os = "macos")]
fn replace_bundle(target: &std::path::Path, bytes: &[u8]) -> Result<()> {
    if !bytes.starts_with(b"PK\x03\x04") {
        bail!("The downloaded file is not a zip of the app");
    }
    let dir = target.parent().ok_or_else(|| anyhow!("no folder"))?;
    let zip = dir.join(".oxytide-update.zip");
    let staging = dir.join(".oxytide-update");
    let _ = std::fs::remove_file(&zip);
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&zip)
        .and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all()))
        .with_context(|| format!("Could not write to {}", dir.display()))?;
    let unpacked = std::process::Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(&zip).arg(&staging).status();
    let _ = std::fs::remove_file(&zip);
    let fresh = staging.join("Oxytide.app");
    if !unpacked.is_ok_and(|s| s.success()) || !fresh.join("Contents/MacOS/oxytide").is_file() {
        let _ = std::fs::remove_dir_all(&staging);
        bail!("The download does not hold Oxytide.app");
    }
    let old = old_path(target);
    let _ = std::fs::remove_dir_all(&old);
    if let Err(e) = std::fs::rename(target, &old) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(anyhow!(e).context("Could not move the old app aside"));
    }
    if let Err(e) = std::fs::rename(&fresh, target) {
        let _ = std::fs::rename(&old, target);
        let _ = std::fs::remove_dir_all(&staging);
        return Err(anyhow!(e).context("Could not put the new app in place"));
    }
    let _ = std::fs::remove_dir_all(&old);
    let _ = std::fs::remove_dir_all(&staging);
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
fn old_path(target: &std::path::Path) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    target.with_file_name(name)
}

/// Delete what an update on Windows left behind (called at startup, after the wait for the old
/// process). The old program is still running for a moment and Windows will not delete a running
/// file, so this keeps trying in the background for a while.
pub fn clean_up() {
    #[cfg(target_os = "macos")]
    if let Some(old) = app_bundle().map(|b| old_path(&b)).filter(|o| o.exists()) {
        let _ = std::fs::remove_dir_all(old);
    }
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        let old = old_path(&exe);
        if old.exists() {
            let _ = std::thread::Builder::new().name("oxytide-cleanup".into()).spawn(move || {
                for _ in 0..60 {
                    match std::fs::remove_file(&old) {
                        Ok(()) => return,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(500)),
                    }
                }
            });
        }
    }
}

/// Start the (updated) program; it waits a moment so this process can quit first.
pub fn start_new_instance() {
    if let Ok(path) = target_path() {
        // an app bundle is started through Launch Services; `-n` even though this one still runs
        let mut command = if app_bundle().is_some() {
            let mut open = std::process::Command::new("/usr/bin/open");
            open.arg("-n").arg(path).arg("--args");
            open
        } else {
            std::process::Command::new(path)
        };
        let _ = command
            .args(["--delay-start", "1500"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("0.3.1", "0.3.0"));
        assert!(is_newer("v0.10.0", "0.9.9"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("0.3.0", "0.3.0"));
        assert!(!is_newer("0.2.9", "0.3.0"));
        assert!(!is_newer("0.3.0-beta", "0.3.0"));
    }

    #[test]
    fn reads_a_release() {
        let release = serde_json::json!({
            "tag_name": "v99.0.0",
            "html_url": "https://github.com/x/y/releases/tag/v99.0.0",
            "body": "notes",
            "assets": [{ "name": asset_name().unwrap_or("none"), "browser_download_url": "https://github.com/x/y/a",
                         "size": 5, "digest": "sha256:ABCD" }]
        });
        let r = parse_release(&release).unwrap().unwrap();
        assert_eq!(r.version, "99.0.0");
        if asset_name().is_some() {
            assert_eq!(r.asset.unwrap().sha256.as_deref(), Some("abcd"));
        }
        let old = serde_json::json!({ "tag_name": "v0.0.1", "assets": [] });
        assert!(parse_release(&old).unwrap().is_none());
    }

    #[test]
    fn finds_the_app_bundle() {
        let bundle = |p: &str| bundle_of(std::path::Path::new(p));
        assert_eq!(bundle("/Applications/Oxytide.app/Contents/MacOS/oxytide"), Some(PathBuf::from("/Applications/Oxytide.app")));
        assert_eq!(bundle("/Users/a/My Apps/Oxytide 2.app/Contents/MacOS/oxytide"), Some(PathBuf::from("/Users/a/My Apps/Oxytide 2.app")));
        assert_eq!(bundle("/Users/a/oxytide/target/release/oxytide"), None);
        assert_eq!(bundle("/Applications/Oxytide/Contents/MacOS/oxytide"), None);
        assert_eq!(bundle("/x.app/Contents/Resources/oxytide"), None);
        assert_eq!(bundle("oxytide"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn swaps_the_app_bundle() {
        let root = std::env::temp_dir().join(format!("oxytide-bundle-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bundle = |dir: &std::path::Path, version: &str| {
            let exe = dir.join("Oxytide.app/Contents/MacOS/oxytide");
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::write(exe, version).unwrap();
        };
        let new = root.join("new");
        bundle(&new, "new");
        let zip = root.join("new.zip");
        let zipped = std::process::Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(new.join("Oxytide.app"))
            .arg(&zip)
            .status()
            .unwrap();
        assert!(zipped.success());
        let apps = root.join("Applications");
        // a renamed copy keeps its name
        std::fs::create_dir_all(&apps).unwrap();
        bundle(&root.join("old"), "old");
        let target = apps.join("Oxytide 2.app");
        std::fs::rename(root.join("old/Oxytide.app"), &target).unwrap();

        replace_bundle(&target, &std::fs::read(&zip).unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(target.join("Contents/MacOS/oxytide")).unwrap(), "new");
        let mut left: Vec<_> = std::fs::read_dir(&apps).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["Oxytide 2.app"]);

        // a zip without the app changes nothing
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("readme.txt"), "x").unwrap();
        let bad = root.join("bad.zip");
        std::process::Command::new("/usr/bin/ditto").args(["-c", "-k"]).arg(&other).arg(&bad).status().unwrap();
        let err = replace_bundle(&target, &std::fs::read(&bad).unwrap()).unwrap_err();
        assert!(format!("{err:#}").contains("does not hold"));
        assert!(replace_bundle(&target, b"<html>not found</html>").is_err());
        assert_eq!(std::fs::read_to_string(target.join("Contents/MacOS/oxytide")).unwrap(), "new");
        let mut left: Vec<_> = std::fs::read_dir(&apps).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["Oxytide 2.app"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn downloads_only_checked_files_from_github() {
        let asset = |url: &str, sha: Option<&str>| Asset { url: url.into(), size: 5, sha256: sha.map(str::to_string) };
        let no_sum = download(&asset("https://github.com/x/y/a", None), |_| {}).unwrap_err();
        assert!(format!("{no_sum:#}").contains("checksum"));
        let bad_sum = download(&asset("https://github.com/x/y/a", Some("abcd")), |_| {}).unwrap_err();
        assert!(format!("{bad_sum:#}").contains("checksum"));
        let elsewhere = download(&asset("https://evil.example/a", Some(&"0".repeat(64))), |_| {}).unwrap_err();
        assert!(format!("{elsewhere:#}").contains("address"));
        let plain = download(&asset("http://github.com/x/y/a", Some(&"0".repeat(64))), |_| {}).unwrap_err();
        assert!(format!("{plain:#}").contains("address"));
        assert!(from_github(&reqwest::Url::parse("https://objects.githubusercontent.com/x").unwrap()));
        assert!(!from_github(&reqwest::Url::parse("https://github.com.evil.example/x").unwrap()));
    }
}
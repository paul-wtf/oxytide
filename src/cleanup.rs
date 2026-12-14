//! One-time tidying of what older versions left on disk. Runs in the background after start;
//! failures are only logged, they never hold up or stop the app.

use std::path::{Path, PathBuf};

/// The folder of the song cache that versions up to 0.8.4 kept (`<cache>/oxytide/audio`).
fn old_song_cache() -> Option<PathBuf> {
    dirs::cache_dir().map(|d| d.join("oxytide").join("audio"))
}

/// Start the clean-up on its own thread.
pub fn spawn() {
    let spawned = std::thread::Builder::new().name("oxytide-cleanup".into()).spawn(run);
    if let Err(e) = spawned {
        log::warn!("clean-up not started: {e}");
    }
}

fn run() {
    if let Some(dir) = old_song_cache() {
        remove_dir(&dir);
    }
}

/// Delete a folder and everything in it; a missing folder is fine.
fn remove_dir(dir: &Path) {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => log::info!("removed {}", dir.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("could not remove {}: {e}", dir.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_is_quiet_about_missing_folders_and_takes_everything() {
        let dir = std::env::temp_dir().join(format!("oxytide-cleanup-{}", std::process::id()));
        remove_dir(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("1-LOSSLESS.audio"), b"x").unwrap();
        remove_dir(&dir);
        assert!(!dir.exists());
    }
}

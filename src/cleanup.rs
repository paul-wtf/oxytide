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
    #[cfg(target_os = "linux")]
    if let (Some(home), Some(data)) = (dirs::home_dir(), dirs::data_dir()) {
        remove_recorder_plugin(&home, &data);
    }
}

/// Versions up to 0.8.4 could install a plugin for GPU Screen Recorder, together with a wrapper
/// `~/.local/bin/gpu-screen-recorder` that starts the real recorder with `-p <plugin>`. Without
/// the plugin that wrapper would keep the recorder from starting, so both go. A file at the
/// wrapper's place that we did not write is never touched.
#[cfg(target_os = "linux")]
fn remove_recorder_plugin(home: &Path, data: &Path) {
    let wrapper = home.join(".local/bin/gpu-screen-recorder");
    if is_our_wrapper(&wrapper) {
        match std::fs::remove_file(&wrapper) {
            Ok(()) => log::info!("removed the GPU Screen Recorder wrapper {}", wrapper.display()),
            Err(e) => log::warn!("could not remove {}: {e}", wrapper.display()),
        }
    }
    remove_dir(&data.join("oxytide").join("gsr"));
    let old = data.join("tidalfast").join("gsr").join("tidalfast_overlay.so");
    match std::fs::remove_file(&old) {
        Ok(()) => log::info!("removed {}", old.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("could not remove {}: {e}", old.display()),
    }
}

/// A small regular file (not a link, not a folder) that names our plugin.
#[cfg(target_os = "linux")]
fn is_our_wrapper(path: &Path) -> bool {
    use std::io::Read;
    /// The wrapper was a few hundred bytes; a big file is someone else's program.
    const MAX: u64 = 16 * 1024;
    let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
    if !meta.file_type().is_file() || meta.len() > MAX {
        return false;
    }
    let mut text = Vec::new();
    let read = std::fs::File::open(path).and_then(|f| f.take(MAX).read_to_end(&mut text));
    if read.is_err() {
        return false;
    }
    let text = String::from_utf8_lossy(&text);
    text.contains("oxytide_overlay") || text.contains("tidalfast_overlay")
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

    #[cfg(target_os = "linux")]
    #[test]
    fn the_recorder_wrapper_goes_only_when_it_is_ours() {
        let root = std::env::temp_dir().join(format!("oxytide-gsr-cleanup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, data) = (root.join("home"), root.join("data"));
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let wrapper = bin.join("gpu-screen-recorder");

        // someone else's program at that place stays
        std::fs::write(&wrapper, "#!/bin/sh\nexec /usr/bin/gpu-screen-recorder \"$@\"\n").unwrap();
        remove_recorder_plugin(&home, &data);
        assert!(wrapper.exists(), "a foreign file is never touched");

        // a link to ours is not followed
        let ours = root.join("ours.sh");
        std::fs::write(&ours, "exec x -p /a/oxytide_overlay.so").unwrap();
        std::fs::remove_file(&wrapper).unwrap();
        std::os::unix::fs::symlink(&ours, &wrapper).unwrap();
        remove_recorder_plugin(&home, &data);
        assert!(std::fs::symlink_metadata(&wrapper).is_ok(), "links stay");
        std::fs::remove_file(&wrapper).unwrap();

        // ours (also the one of the tidalfast days) goes, with the plugin files
        for name in ["oxytide_overlay", "tidalfast_overlay"] {
            std::fs::write(&wrapper, format!("#!/bin/sh\n# written by oxytide\nexec \"/usr/bin/gpu-screen-recorder\" \"$@\" -p \"/x/{name}.so\"\n")).unwrap();
            std::fs::create_dir_all(data.join("oxytide/gsr")).unwrap();
            std::fs::write(data.join("oxytide/gsr/oxytide_overlay.so"), b"so").unwrap();
            std::fs::create_dir_all(data.join("tidalfast/gsr")).unwrap();
            std::fs::write(data.join("tidalfast/gsr/tidalfast_overlay.so"), b"so").unwrap();
            remove_recorder_plugin(&home, &data);
            assert!(!wrapper.exists(), "{name}");
            assert!(!data.join("oxytide/gsr").exists());
            assert!(!data.join("tidalfast/gsr/tidalfast_overlay.so").exists());
        }
        // nothing there: nothing to do, no error
        remove_recorder_plugin(&home, &data);
        let _ = std::fs::remove_dir_all(&root);
    }
}

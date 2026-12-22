//! Desktop integration: registers oxytide as the handler for `spotify:` and
//! `tidal:` links so clicking them (in a browser, in Discord …) opens the app.

/// The app icon (window, taskbar, launcher).
pub const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

/// The file that starts this program: the `AppImage` itself (its mount point
/// disappears when it quits), or the executable.
#[cfg(any(target_os = "linux", windows))]
fn launcher_path() -> Option<std::path::PathBuf> {
    match std::env::var_os("APPIMAGE") {
        Some(p) if cfg!(target_os = "linux") => Some(p.into()),
        _ => current_exe(),
    }
}

/// Path of the running executable. On Linux, `current_exe` appends
/// " (deleted)" when the file was replaced while running (an install over a
/// running instance); that suffix is not part of the path.
pub fn current_exe() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let text = exe.to_string_lossy();
    match text.strip_suffix(" (deleted)") {
        Some(p) => Some(p.into()),
        None => Some(exe),
    }
}

/// Make oxytide the handler for `spotify:` and `tidal:` links (what a
/// browser opens after asking "open in oxytide?"), or give that up again.
/// Does nothing when everything is already as wanted.
#[cfg(target_os = "linux")]
pub fn set_link_handler(enabled: bool) {
    let (Some(dir), Some(exe)) = (dirs::data_dir(), launcher_path()) else {
        return;
    };
    let dir = dir.join("applications");
    let path = dir.join("oxytide.desktop");
    let mime = if enabled { "MimeType=x-scheme-handler/spotify;x-scheme-handler/tidal;\n" } else { "" };
    let content = format!(
        "[Desktop Entry]\nType=Application\nName=Oxytide\nComment=A simple, native TIDAL client\n\
         Exec=\"{}\" %u\nIcon=oxytide\nTerminal=false\nCategories=AudioVideo;Audio;Player;\n\
         {mime}StartupWMClass=oxytide\nActions=PlayPause;Next;Previous;Show;Quit;\n{actions}",
        desktop_quote(&exe.to_string_lossy()),
        actions = [("PlayPause", "Play/Pause", "--play-pause"), ("Next", "Next", "--next"), ("Previous", "Previous", "--previous"), ("Show", "Show window", "--show"), ("Quit", "Quit", "--quit")]
            .iter()
            .fold(String::new(), |mut all, (id, name, flag)| {
                let _ = std::fmt::Write::write_fmt(&mut all, format_args!("\n[Desktop Action {id}]\nName={name}\nExec=\"{}\" {flag}\n", desktop_quote(&exe.to_string_lossy())));
                all
            })
    );
    install_icon();
    let changed = std::fs::read_to_string(&path).map_or(true, |old| old != content);
    if changed {
        let _ = std::fs::create_dir_all(&dir);
        if std::fs::write(&path, content).is_err() {
            return;
        }
        let _ = std::process::Command::new("update-desktop-database").arg(&dir).status();
    }
    if !enabled {
        return;
    }
    // claim the schemes unless we already are the default (another app may
    // have taken over since). `gio` knows the truth even where `xdg-mime`
    // can't tell (it needs qtpaths on KDE).
    for scheme in ["spotify", "tidal"] {
        let mime_type = format!("x-scheme-handler/{scheme}");
        let ours = std::process::Command::new("gio")
            .args(["mime", &mime_type])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .is_some_and(|text| text.lines().next().is_some_and(|l| l.contains("oxytide.desktop")));
        if ours && !changed {
            continue;
        }
        let gio = std::process::Command::new("gio")
            .args(["mime", &mime_type, "oxytide.desktop"])
            .output()
            .is_ok_and(|o| o.status.success());
        if !gio {
            let _ = std::process::Command::new("xdg-mime").args(["default", "oxytide.desktop", &mime_type]).status();
        }
    }
}

/// Registers (or removes) the URL protocols in the current user's registry,
/// which is what makes a browser offer to open the link in oxytide.
#[cfg(windows)]
pub fn set_link_handler(enabled: bool) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Some(exe) = launcher_path() else { return };
    let reg = |args: &[&str]| {
        let _ = std::process::Command::new("reg").args(args).creation_flags(CREATE_NO_WINDOW).status();
    };
    for scheme in ["spotify", "tidal"] {
        let key = format!("HKCU\\Software\\Classes\\{scheme}");
        if !enabled {
            reg(&["delete", &key, "/f"]);
            continue;
        }
        reg(&["add", &key, "/ve", "/d", &format!("URL:{scheme} Protocol"), "/f"]);
        reg(&["add", &key, "/v", "URL Protocol", "/d", "", "/f"]);
        reg(&[
            "add",
            &format!("{key}\\shell\\open\\command"),
            "/ve",
            "/d",
            &format!("\"{}\" \"%1\"", exe.display()),
            "/f",
        ]);
    }
}

/// Escape a path for a quoted argument in a desktop entry's `Exec=` line (the desktop entry
/// spec: `"`, `` ` ``, `$` and backslashes get a backslash, and the value escapes backslashes once more).
#[cfg(target_os = "linux")]
fn desktop_quote(path: &str) -> String {
    let mut out = String::new();
    for c in path.chars() {
        match c {
            '"' | '`' | '$' => {
                out.push_str("\\\\");
                out.push(c);
            }
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            '\n' | '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// Puts the icon where launchers and Wayland taskbars look it up by name.
#[cfg(target_os = "linux")]
fn install_icon() {
    let Some(dir) = dirs::data_dir().map(|d| d.join("icons/hicolor/256x256/apps")) else {
        return;
    };
    let path = dir.join("oxytide.png");
    if std::fs::read(&path).is_ok_and(|old| old == ICON_PNG) {
        return;
    }
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(path, ICON_PNG);
}

#[cfg(target_os = "macos")]
pub use crate::macos::set_link_handler;

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
pub fn set_link_handler(_enabled: bool) {}

/// Windows: the icon in the taskbar, the program's name on disk and its Start menu entry.
#[cfg(windows)]
pub mod windows {
    use std::ffi::c_void;
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    #[link(name = "user32")]
    extern "system" {
        fn LoadImageW(instance: *mut c_void, name: *const u16, kind: u32, cx: i32, cy: i32, flags: u32) -> *mut c_void;
        fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn GetSystemMetrics(index: i32) -> i32;
        fn GetDpiForWindow(hwnd: *mut c_void) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    }

    /// Give the window both icons from the exe's resources. winit only sets the small one (title
    /// bar), and without the big one the taskbar and Alt+Tab show a blank program icon.
    pub fn set_window_icons(hwnd: *mut c_void) {
        const WM_SETICON: u32 = 0x0080;
        const IMAGE_ICON: u32 = 1;
        const SM_CXICON: i32 = 11;
        const SM_CXSMICON: i32 = 49;
        // SAFETY: plain Win32 calls with a valid window of this process; the resource id 1 is the
        // icon that build.rs puts into the exe (`MAKEINTRESOURCE(1)`), a missing one gives null.
        unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            let scaled = |metric: i32| GetSystemMetrics(metric).max(16) * dpi / 96;
            for (which, size) in [(1usize, scaled(SM_CXICON)), (0usize, scaled(SM_CXSMICON))] {
                let icon = LoadImageW(module, std::ptr::without_provenance::<u16>(1), IMAGE_ICON, size, size, 0);
                if !icon.is_null() {
                    SendMessageW(hwnd, WM_SETICON, which, icon as isize);
                }
            }
        }
    }

    /// Where Oxytide lives once installed: `%LOCALAPPDATA%\\Programs\\Oxytide\\Oxytide.exe`.
    fn install_path() -> Option<std::path::PathBuf> {
        Some(dirs::data_local_dir()?.join("Programs").join("Oxytide").join("Oxytide.exe"))
    }

    /// Started from somewhere else (the downloads folder): copy the program to its place and start
    /// it from there. Returns true when that copy now runs and this process should end. A
    /// `portable.txt` next to the program or `--no-install` keep it where it is.
    pub fn install_if_needed() -> bool {
        let (Some(exe), Some(target)) = (super::current_exe(), install_path()) else { return false };
        let portable = exe.parent().is_some_and(|d| d.join("portable.txt").exists());
        if portable || std::env::args().any(|a| a == "--no-install") {
            return false;
        }
        let same = |a: &std::path::Path, b: &std::path::Path| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy());
        if same(&exe, &target) {
            return false;
        }
        let Some(dir) = target.parent() else { return false };
        let tmp = dir.join("Oxytide.exe.new");
        let copied = std::fs::create_dir_all(dir).and_then(|()| std::fs::copy(&exe, &tmp)).and_then(|_| std::fs::rename(&tmp, &target));
        if let Err(e) = copied {
            log::warn!("could not install to {}: {e}", target.display());
            let _ = std::fs::remove_file(&tmp);
            return false;
        }
        let started = std::process::Command::new(&target)
            .args(std::env::args_os().skip(1))
            .env("OXYTIDE_INSTALLED_FROM", &exe)
            .spawn()
            .is_ok();
        if !started {
            log::warn!("could not start the installed copy");
        }
        started
    }

    fn reg(args: &[&str]) {
        let _ = std::process::Command::new("reg").args(args).creation_flags(CREATE_NO_WINDOW).status();
    }

    const UNINSTALL_KEY: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Oxytide";

    /// The entry in "Installed apps", so Oxytide can be removed like other programs.
    pub fn register_uninstall() {
        let Some(exe) = super::current_exe() else { return };
        let exe = exe.to_string_lossy().into_owned();
        let dir = std::path::Path::new(&exe).parent().map_or_else(String::new, |d| d.to_string_lossy().into_owned());
        let quoted = format!("\"{exe}\"");
        for (name, value) in [
            ("DisplayName", "Oxytide".to_string()),
            ("DisplayVersion", env!("CARGO_PKG_VERSION").to_string()),
            ("Publisher", "Oxytide".to_string()),
            ("DisplayIcon", format!("{quoted},0")),
            ("InstallLocation", dir),
            ("UninstallString", format!("{quoted} --uninstall")),
        ] {
            reg(&["add", UNINSTALL_KEY, "/v", name, "/t", "REG_SZ", "/d", &value, "/f"]);
        }
        reg(&["add", UNINSTALL_KEY, "/v", "NoModify", "/t", "REG_DWORD", "/d", "1", "/f"]);
        reg(&["add", UNINSTALL_KEY, "/v", "NoRepair", "/t", "REG_DWORD", "/d", "1", "/f"]);
    }

    /// `--uninstall`: remove the link handler, the Start menu entry, the "Installed apps" entry and
    /// the program folder (once this process has ended). Settings and downloads stay.
    pub fn uninstall() {
        super::set_link_handler(false);
        if let Some(link) = dirs::data_dir().map(|d| d.join("Microsoft\\Windows\\Start Menu\\Programs\\Oxytide.lnk")) {
            let _ = std::fs::remove_file(link);
        }
        reg(&["delete", UNINSTALL_KEY, "/f"]);
        let Some(dir) = install_path().and_then(|p| p.parent().map(std::path::Path::to_path_buf)) else { return };
        // the folder reaches PowerShell as an environment variable, never as part of the script
        let script = "Start-Sleep -Seconds 2; Remove-Item -LiteralPath $env:OXYTIDE_DIR -Recurse -Force";
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
            .env("OXYTIDE_DIR", &dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    /// The Start menu entry, pointing at this program. Made (or corrected) in the background when
    /// it is missing or points elsewhere.
    pub fn ensure_start_menu_entry() {
        let (Some(exe), Some(programs)) = (super::current_exe(), dirs::data_dir().map(|d| d.join("Microsoft\\Windows\\Start Menu\\Programs"))) else {
            return;
        };
        let link = programs.join("Oxytide.lnk");
        // what the entry was last made for (reading a .lnk needs COM; a note next to the settings does not)
        let note = dirs::config_dir().map(|d| d.join("oxytide").join("start-menu-entry"));
        let wanted = exe.to_string_lossy().into_owned();
        let done = link.exists() && note.as_ref().is_some_and(|n| std::fs::read_to_string(n).is_ok_and(|t| t == wanted));
        if done {
            return;
        }
        let _ = std::fs::create_dir_all(&programs);
        // the paths reach PowerShell as environment variables, never as part of the script text
        let script = "$s = (New-Object -ComObject WScript.Shell).CreateShortcut($env:OXYTIDE_LINK); \
                      $s.TargetPath = $env:OXYTIDE_EXE; $s.WorkingDirectory = $env:OXYTIDE_DIR; \
                      $s.IconLocation = $env:OXYTIDE_EXE + ',0'; $s.Description = 'A simple, native TIDAL client'; $s.Save()";
        let dir = exe.parent().map_or_else(String::new, |d| d.to_string_lossy().into_owned());
        let made = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
            .env("OXYTIDE_LINK", &link)
            .env("OXYTIDE_EXE", &wanted)
            .env("OXYTIDE_DIR", &dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .is_ok_and(|s| s.success());
        if made {
            if let Some(note) = note {
                let _ = crate::fsx::write_private(&note, wanted.as_bytes());
            }
        } else {
            log::warn!("could not create the Start menu entry");
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn paths_are_quoted_for_desktop_entries() {
        assert_eq!(desktop_quote("/opt/Oxytide/oxytide"), "/opt/Oxytide/oxytide");
        assert_eq!(desktop_quote("/a b/$x\"y`z%"), "/a b/\\\\$x\\\\\"y\\\\`z%%");
        assert_eq!(desktop_quote("/a\\b"), "/a\\\\\\\\b");
    }
}

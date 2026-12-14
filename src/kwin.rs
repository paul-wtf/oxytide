//! Asking KDE Plasma whether the session is ending.

use std::process::{Command, Stdio};

/// Is Plasma logging out or shutting down right now? Asked when the window is told to close: that
/// must end the app then, not send it to the tray (which would hold up the shutdown).
pub fn session_ending() -> bool {
    Command::new("dbus-send")
        .args([
            "--session",
            "--print-reply",
            "--reply-timeout=500",
            "--dest=org.kde.ksmserver",
            "/KSMServer",
            "org.kde.KSMServerInterface.isShuttingDown",
        ])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|out| out.status.success() && String::from_utf8_lossy(&out.stdout).contains("boolean true"))
}

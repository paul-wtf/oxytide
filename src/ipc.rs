//! Single-instance support: a second `oxytide <link>` hands its argument to
//! the running instance instead of opening another window.

use std::sync::mpsc::Receiver;

#[cfg(unix)]
mod imp {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::mpsc::{self, Receiver};

    use std::io::Read;
    use std::time::Duration;

    /// Longest message accepted (a link, or "focus").
    const MAX_LINE: u64 = 4096;

    fn socket_path() -> PathBuf {
        // a private folder: in the shared temp folder another user could take the name first
        crate::fsx::runtime_dir().join("oxytide.sock")
    }

    /// Send `message` to a running instance. True if one took it.
    pub fn forward(message: &str) -> bool {
        match UnixStream::connect(socket_path()) {
            Ok(mut stream) => {
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                stream.write_all(format!("{message}\n").as_bytes()).is_ok()
            }
            Err(_) => false,
        }
    }

    pub fn listen() -> Receiver<String> {
        let (tx, rx) = mpsc::channel();
        let path = socket_path();
        let _ = std::fs::remove_file(&path);
        match UnixListener::bind(&path) {
            Ok(listener) => {
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                }
                std::thread::spawn(move || {
                    for stream in listener.incoming().flatten() {
                        // a client that connects and says nothing must not block the next one
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let reader = BufReader::new(stream.take(MAX_LINE * 4));
                        for line in reader.lines().map_while(Result::ok).take(4) {
                            if line.len() as u64 > MAX_LINE {
                                continue;
                            }
                            let _ = tx.send(line);
                            crate::wake::wake();
                        }
                    }
                });
            }
            Err(e) => log::warn!("single-instance socket unavailable: {e}"),
        }
        rx
    }
}

/// Windows: a named pipe per user and session. Its default security lets only this user (and
/// the system) write to it; remote clients are refused, and the first instance owns the name.
#[cfg(windows)]
mod imp {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::windows::io::FromRawHandle;
    use std::sync::mpsc::{self, Receiver};

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND};
    use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT};

    const MAX_LINE: u64 = 4096;

    fn pipe_name() -> String {
        let user: String = std::env::var("USERNAME").unwrap_or_default().chars().filter(char::is_ascii_alphanumeric).take(64).collect();
        let mut session = 0u32;
        // SAFETY: `session` is a valid place for the answer.
        unsafe { windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(std::process::id(), &raw mut session) };
        format!(r"\\.\pipe\oxytide-{user}-{session}")
    }

    pub fn forward(message: &str) -> bool {
        match std::fs::OpenOptions::new().write(true).open(pipe_name()) {
            Ok(mut pipe) => pipe.write_all(format!("{message}\n").as_bytes()).is_ok(),
            Err(_) => false,
        }
    }

    fn create(first: bool) -> Option<std::fs::File> {
        let name: Vec<u16> = pipe_name().encode_utf16().chain(std::iter::once(0)).collect();
        let flags = PIPE_ACCESS_INBOUND | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
        // SAFETY: `name` is a NUL-terminated wide string; no security attributes (the default).
        let handle = unsafe { CreateNamedPipeW(name.as_ptr(), flags, PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, 0, 4096, 0, std::ptr::null()) };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: a fresh pipe handle; waiting for a client is its only use before reading.
        let connected = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) } != 0 || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
        if !connected {
            // SAFETY: the handle is ours and not used again.
            unsafe { CloseHandle(handle) };
            return None;
        }
        // SAFETY: the handle is ours; the File closes it.
        Some(unsafe { std::fs::File::from_raw_handle(handle) })
    }

    pub fn listen() -> Receiver<String> {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("oxytide-ipc".into()).spawn(move || {
            let mut first = true;
            loop {
                let Some(pipe) = create(first) else {
                    if first {
                        log::warn!("single-instance pipe unavailable");
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    continue;
                };
                first = false;
                let reader = BufReader::new(pipe.take(MAX_LINE * 4));
                for line in reader.lines().map_while(Result::ok).take(4) {
                    if line.len() as u64 > MAX_LINE {
                        continue;
                    }
                    if tx.send(line).is_err() {
                        return;
                    }
                    crate::wake::wake();
                }
            }
        });
        if let Err(e) = spawned {
            log::warn!("no single-instance thread: {e}");
        }
        rx
    }
}

/// Send `message` to a running instance, with the activation token this process was started
/// with (so the running one may bring its window to the front). True if one took it.
pub fn forward(message: &str) -> bool {
    #[cfg(target_os = "linux")]
    let message: std::borrow::Cow<'_, str> = match crate::activation::startup_token() {
        Some(token) => format!("activate {token}\n{message}").into(),
        None => message.into(),
    };
    #[cfg(not(target_os = "linux"))]
    let message: std::borrow::Cow<'_, str> = message.into();
    imp::forward(&message)
}

/// The IPC command of a command-line flag.
pub fn command_of(arg: &str) -> Option<&'static str> {
    Some(match arg {
        "--show" => "show",
        "--play-pause" => "play-pause",
        "--next" => "next",
        "--previous" => "previous",
        "--quit" => "quit",
        _ => return None,
    })
}

pub fn listen() -> Receiver<String> {
    imp::listen()
}

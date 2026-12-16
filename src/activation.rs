//! Bringing the window to the front on Wayland.
//!
//! A Wayland program may not raise its own window; it needs a token from the compositor that says
//! the user asked for it (`xdg-activation`). A second `oxytide` started from a launcher, a link or a
//! `.desktop` action gets one in `XDG_ACTIVATION_TOKEN` and hands it over (see `ipc`); the running
//! instance then activates its window with it. winit has no way to do that (its `focus_window` does
//! nothing on Wayland), so this talks to the compositor itself, over the window's own connection.

use std::ffi::c_void;
use std::ptr::NonNull;

use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

/// The longest token taken from another process.
const MAX_TOKEN: usize = 256;

/// The window's Wayland connection and surface.
#[derive(Clone, Copy)]
pub struct Surface {
    display: NonNull<c_void>,
    surface: NonNull<c_void>,
}

impl Surface {
    /// The Wayland handles of a window, if it is a Wayland window.
    pub fn of(window: &impl raw_window_handle::HasWindowHandle, display: &impl raw_window_handle::HasDisplayHandle) -> Option<Self> {
        let raw_window_handle::RawWindowHandle::Wayland(w) = window.window_handle().ok()?.as_raw() else { return None };
        let raw_window_handle::RawDisplayHandle::Wayland(d) = display.display_handle().ok()?.as_raw() else { return None };
        Some(Self { display: d.display, surface: w.surface })
    }
}

/// A token as another process may send it: printable ASCII of sensible length.
pub fn valid_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= MAX_TOKEN && token.bytes().all(|b| b.is_ascii_graphic())
}

struct State;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<XdgActivationV1, ()> for State {
    fn event(_: &mut Self, _: &XdgActivationV1, _: <XdgActivationV1 as Proxy>::Event, (): &(), _: &Connection, _: &QueueHandle<Self>) {}
}

/// Ask the compositor to bring `surface` to the front, with `token`.
///
/// # Safety
///
/// `surface` must hold the handles of a window that is open now (they stay valid for this call).
pub unsafe fn activate(surface: Surface, token: &str) -> Result<(), String> {
    if !valid_token(token) {
        return Err("not a valid activation token".into());
    }
    // SAFETY: the display belongs to the open window and outlives this call; the backend made
    // from it is dropped before returning, and it does not close a display it did not open.
    let backend = unsafe { Backend::from_foreign_display(surface.display.as_ptr().cast()) };
    let conn = Connection::from_backend(backend);
    let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
    let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ()).map_err(|e| format!("the compositor has no xdg-activation: {e}"))?;
    // SAFETY: the surface pointer is the open window's wl_surface, alive for this call.
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.surface.as_ptr().cast()) }.map_err(|e| e.to_string())?;
    let wl_surface = WlSurface::from_id(&conn, id).map_err(|e| e.to_string())?;
    activation.activate(token.to_string(), &wl_surface);
    activation.destroy();
    queue.roundtrip(&mut State).map_err(|e| e.to_string())?;
    Ok(())
}

/// Take a window that was closed to the tray off the screen.
///
/// On Wayland, winit takes a closed window down only on the next turn of its event loop, and
/// that loop does not turn while the app waits in the tray: without this, the window stayed on
/// the screen, frozen, until the desktop offered to end the "not responding" program. A surface
/// without a buffer is not shown; winit destroys it when the window is opened again.
///
/// # Safety
///
/// `surface` must hold the handles of a window that eframe has closed and winit not yet taken
/// down (between the return of `run_native` and the next one): its surface and connection are
/// still alive then.
pub unsafe fn unmap(surface: Surface) -> Result<(), String> {
    // SAFETY: as in `activate`: the connection outlives this call and is not closed by it.
    let backend = unsafe { Backend::from_foreign_display(surface.display.as_ptr().cast()) };
    let conn = Connection::from_backend(backend);
    // SAFETY: the caller promises the surface is still alive.
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.surface.as_ptr().cast()) }.map_err(|e| e.to_string())?;
    let wl_surface = WlSurface::from_id(&conn, id).map_err(|e| e.to_string())?;
    wl_surface.attach(None, 0, 0);
    wl_surface.commit();
    conn.flush().map_err(|e| e.to_string())
}

/// The token this process was started with, if any (and only once: it is taken out of the
/// environment's meaning by being used).
pub fn startup_token() -> Option<String> {
    ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"].iter().find_map(|k| std::env::var(k).ok()).filter(|t| valid_token(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_tokens_are_taken() {
        assert!(valid_token("kwin-1234_abc"));
        assert!(!valid_token(""));
        assert!(!valid_token("a b"));
        assert!(!valid_token("a\nb"));
        assert!(!valid_token(&"x".repeat(300)));
    }
}

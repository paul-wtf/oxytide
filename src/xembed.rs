//! The tray icon for X11 panels without `StatusNotifierItem` support (the old `XEmbed` system tray of
//! i3bar, XFCE, LXDE, …): a small window docked into the panel. Left click shows or hides the
//! window, middle click plays or pauses. There is no menu: the launcher's actions and the media
//! controls cover that.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt, CreateGCAux, CreateWindowAux, EventMask, ImageFormat, PropMode, VisualClass, Window, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

const SIZE: u16 = 22;
const SYSTEM_TRAY_REQUEST_DOCK: u32 = 0;

/// What a click on the icon asks for.
pub enum Click {
    Window,
    PlayPause,
}

pub struct XEmbedTray {
    conn: Arc<RustConnection>,
    window: Window,
    stop: Arc<AtomicBool>,
}

impl XEmbedTray {
    /// Dock an icon (`rgba`, `SIZE` square) into the X11 system tray, if there is one.
    pub fn start(rgba: &[u8], on_click: impl Fn(Click) + Send + 'static) -> Result<Self, String> {
        let (conn, screen_num) = x11rb::connect(None).map_err(|e| e.to_string())?;
        let conn = Arc::new(conn);
        let atom = |name: &str| -> Result<u32, String> { Ok(conn.intern_atom(false, name.as_bytes()).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?.atom) };
        let selection = atom(&format!("_NET_SYSTEM_TRAY_S{screen_num}"))?;
        let manager = conn.get_selection_owner(selection).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?.owner;
        if manager == x11rb::NONE {
            return Err("no X11 system tray".into());
        }
        let screen = conn.setup().roots.get(screen_num).ok_or("no X11 screen")?.clone();

        // a 32-bit visual where the tray offers one (the icon keeps its transparency), else the
        // screen's own, with the icon on a dark background
        let tray_visual = atom("_NET_SYSTEM_TRAY_VISUAL")?;
        let offered = conn
            .get_property(false, manager, tray_visual, AtomEnum::VISUALID, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().and_then(|mut v| v.next()));
        let argb = offered.and_then(|id| {
            screen.allowed_depths.iter().find_map(|d| (d.depth == 32).then(|| d.visuals.iter().find(|v| v.visual_id == id && v.class == VisualClass::TRUE_COLOR)).flatten().map(|v| (32u8, v.visual_id)))
        });
        let (depth, visual) = argb.unwrap_or((screen.root_depth, screen.root_visual));
        let window = conn.generate_id().map_err(|e| e.to_string())?;
        let mut aux = CreateWindowAux::new().event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::STRUCTURE_NOTIFY).border_pixel(0).background_pixel(0);
        if depth == 32 {
            let colormap = conn.generate_id().map_err(|e| e.to_string())?;
            conn.create_colormap(x11rb::protocol::xproto::ColormapAlloc::NONE, colormap, screen.root, visual).map_err(|e| e.to_string())?;
            aux = aux.colormap(colormap);
        }
        conn.create_window(depth, window, screen.root, 0, 0, SIZE, SIZE, 0, WindowClass::INPUT_OUTPUT, visual, &aux).map_err(|e| e.to_string())?;
        let xembed_info = atom("_XEMBED_INFO")?;
        // version 0, mapped
        conn.change_property32(PropMode::REPLACE, window, xembed_info, xembed_info, &[0, 1]).map_err(|e| e.to_string())?;
        conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_NAME, AtomEnum::STRING, b"Oxytide").map_err(|e| e.to_string())?;
        conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS, AtomEnum::STRING, b"oxytide\0Oxytide\0").map_err(|e| e.to_string())?;
        let opcode = atom("_NET_SYSTEM_TRAY_OPCODE")?;
        let dock = ClientMessageEvent::new(32, manager, opcode, [x11rb::CURRENT_TIME, SYSTEM_TRAY_REQUEST_DOCK, window, 0, 0]);
        conn.send_event(false, manager, EventMask::NO_EVENT, dock).map_err(|e| e.to_string())?;
        conn.flush().map_err(|e| e.to_string())?;

        // the picture, in the window's pixel format (BGRA little endian)
        let mut pixels = Vec::with_capacity(rgba.len());
        for &[r, g, b, a] in rgba.as_chunks::<4>().0 {
            let (r, g, b, a) = (u32::from(r), u32::from(g), u32::from(b), u32::from(a));
            if depth == 32 {
                // premultiplied, as compositors expect
                pixels.extend_from_slice(&[(b * a / 255) as u8, (g * a / 255) as u8, (r * a / 255) as u8, a as u8]);
            } else {
                let bg = 0x30;
                let mix = |c: u32| ((c * a + bg * (255 - a)) / 255) as u8;
                pixels.extend_from_slice(&[mix(b), mix(g), mix(r), 0]);
            }
        }

        let stop = Arc::new(AtomicBool::new(false));
        let (thread_conn, thread_stop) = (conn.clone(), stop.clone());
        let gc = conn.generate_id().map_err(|e| e.to_string())?;
        conn.create_gc(gc, window, &CreateGCAux::new()).map_err(|e| e.to_string())?;
        std::thread::Builder::new()
            .name("oxytide-xembed".into())
            .spawn(move || {
                let conn = thread_conn;
                while !thread_stop.load(Ordering::Relaxed) {
                    let Ok(event) = conn.wait_for_event() else { break };
                    match event {
                        Event::Expose(_) => {
                            let _ = conn.put_image(ImageFormat::Z_PIXMAP, window, gc, SIZE, SIZE, 0, 0, 0, depth, &pixels);
                            let _ = conn.flush();
                        }
                        Event::ButtonPress(b) => match b.detail {
                            1 => on_click(Click::Window),
                            2 => on_click(Click::PlayPause),
                            _ => {}
                        },
                        Event::DestroyNotify(d) if d.window == window => break,
                        _ => {}
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { conn, window, stop })
    }
}

impl Drop for XEmbedTray {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // destroying the window wakes the event thread, which then ends
        let _ = self.conn.destroy_window(self.window);
        let _ = self.conn.flush();
    }
}

/// The icon size the tray uses.
pub const ICON_SIZE: u32 = SIZE as u32;

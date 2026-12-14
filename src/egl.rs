//! Giving the GPU memory of a closed window back.
//!
//! glutin never calls `eglTerminate` (other users of the same display could still need it), so
//! after the window and its GL context are gone, Mesa keeps the display with all its buffers:
//! tens of megabytes of video memory for a window that no longer exists. Oxytide is the only user
//! of EGL in the process, so once eframe has dropped everything the display can be terminated; the
//! next window initialises it again.

use std::ffi::c_void;

type Display = *mut c_void;

struct Egl {
    lib: libloading::Library,
}

impl Egl {
    fn open() -> Option<Self> {
        // SAFETY: libEGL is a plain C library without initialisers that matter here; when eframe
        // used it, it is loaded already and this only takes another reference.
        let lib = unsafe { libloading::Library::new("libEGL.so.1") }.ok()?;
        Some(Self { lib })
    }

    fn current_display(&self) -> Option<Display> {
        // SAFETY: the signature is EGL's `EGLDisplay eglGetCurrentDisplay(void)`.
        let get = unsafe { self.lib.get::<unsafe extern "C" fn() -> Display>(b"eglGetCurrentDisplay\0") }.ok()?;
        // SAFETY: takes no arguments; returns EGL_NO_DISPLAY (null) without a current context.
        let display = unsafe { get() };
        (!display.is_null()).then_some(display)
    }

    fn terminate(&self, display: Display) {
        // A context that is still current on this thread is only destroyed (with all its textures
        // and buffers) once it is no longer current: glutin drops it without releasing it.
        // SAFETY: the signature is EGL's
        // `EGLBoolean eglMakeCurrent(EGLDisplay, EGLSurface, EGLSurface, EGLContext)`.
        if let Ok(make_current) = unsafe {
            self.lib.get::<unsafe extern "C" fn(Display, *mut c_void, *mut c_void, *mut c_void) -> u32>(b"eglMakeCurrent\0")
        } {
            // SAFETY: releasing (no surfaces, no context) is always allowed on an initialised display.
            let ok = unsafe { make_current(display, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
            log::debug!("eglMakeCurrent(none): {ok}");
        }
        // SAFETY: the signature is EGL's `EGLBoolean eglTerminate(EGLDisplay)`.
        let Ok(terminate) = (unsafe { self.lib.get::<unsafe extern "C" fn(Display) -> u32>(b"eglTerminate\0") }) else {
            return;
        };
        // SAFETY: `display` came from eglGetCurrentDisplay of this library; terminating a display
        // that has no current context any more only frees its resources (and is a no-op for an
        // unknown one, which returns EGL_FALSE).
        let ok = unsafe { terminate(display) };
        log::debug!("eglTerminate: {ok}");
    }
}

/// The EGL display of the window that is closing, noted while its context is still current.
#[derive(Default)]
pub struct Closing(Option<usize>);

impl Closing {
    /// Call while the window's GL context is current (in `on_exit`).
    pub fn note(&mut self) {
        self.0 = Egl::open().and_then(|egl| egl.current_display()).map(|d| d as usize);
        log::debug!("EGL display of the closing window: {:?}", self.0);
    }

    /// Call once the window is gone (after `run_native` returned).
    pub fn release(&mut self) {
        let Some(display) = self.0.take() else { return };
        if let Some(egl) = Egl::open() {
            egl.terminate(display as Display);
        }
    }
}

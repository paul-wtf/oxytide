//! Wakes the threads that wait for something to happen: the core loop (events from the network,
//! the audio engine, the desktop, a second instance) and the main thread while no window is open.
//!
//! A counter that goes up with every wake-up; a waiter remembers the value it has seen and sleeps
//! until it changes or the timeout passes. Every waiter sees every wake-up, so the core and the main
//! thread can wait at the same time. An open window is asked for a new frame as well.

use std::sync::{Condvar, Mutex};
use std::time::Duration;

static COUNT: Mutex<u64> = Mutex::new(0);
static CHANGED: Condvar = Condvar::new();
/// A signal (SIGTERM, SIGINT, SIGHUP) asked the app to end.
static QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Ask the app to end (it saves and closes on its next tick).
#[cfg_attr(not(unix), allow(dead_code, reason = "only Unix signals ask for it"))]
pub fn request_quit() {
    QUIT.store(true, std::sync::atomic::Ordering::Relaxed);
    wake();
}

pub fn quit_requested() -> bool {
    QUIT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Something happened that can wait for the window's next frame (it draws on its own schedule):
/// wake only the waiters.
pub fn nudge() {
    let mut count = COUNT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *count = count.wrapping_add(1);
    CHANGED.notify_all();
}

/// The open window, which draws its next frame when woken.
static WINDOW: Mutex<Option<eframe::egui::Context>> = Mutex::new(None);

/// Something happened: let every waiter look, and the window draw.
pub fn wake() {
    nudge();
    let window = WINDOW.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    if let Some(ctx) = window {
        ctx.request_repaint();
    }
}

/// The window that is open now (`None` once it is closed).
pub fn set_window(ctx: Option<eframe::egui::Context>) {
    *WINDOW.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = ctx;
}

/// One thread's view of the wake-ups.
pub struct Waiter {
    seen: u64,
}

impl Waiter {
    pub fn new() -> Self {
        Self { seen: *COUNT.lock().unwrap_or_else(std::sync::PoisonError::into_inner) }
    }

    /// Sleep until the next wake-up (one that came after the last call counts at once) or until
    /// `timeout` has passed.
    pub fn wait(&mut self, timeout: Duration) {
        let count = COUNT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (count, _) = CHANGED
            .wait_timeout_while(count, timeout, |c| *c == self.seen)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.seen = *count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_wake_up_reaches_every_waiter_and_is_not_lost() {
        let mut a = Waiter::new();
        let mut b = Waiter::new();
        // a wake-up before the wait is not missed
        wake();
        let t = Instant::now();
        a.wait(Duration::from_secs(5));
        b.wait(Duration::from_secs(5));
        assert!(t.elapsed() < Duration::from_secs(1));
        // a wake-up from another thread ends a wait
        let handle = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            wake();
        });
        let t = Instant::now();
        a.wait(Duration::from_secs(5));
        assert!(t.elapsed() < Duration::from_secs(2));
        handle.join().unwrap();
        // nothing new: the timeout ends it (other tests may wake it sooner, never later)
        let mut c = Waiter::new();
        let t = Instant::now();
        c.wait(Duration::from_millis(30));
        assert!(t.elapsed() < Duration::from_secs(2));
    }
}

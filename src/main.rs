#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]
//! oxytide — a simple, native TIDAL client built with egui.
// Numbers move between pixels (f32), samples and frames (usize, u32, i16) and seconds (f64) all
// through the app; those conversions are meant and their values are in range by construction
// (where they are not, the code clamps or uses `try_from` first).
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    reason = "pixel, sample and time arithmetic; ranges are checked where they matter"
)]
// The views are drawn top to bottom in one function each, and the settings mirror settings.json.
#![allow(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::struct_excessive_bools,
    reason = "a view reads best as one function; the settings file's format is fixed"
)]
#![allow(clippy::many_single_char_names, clippy::similar_names, reason = "colour and DSP formulas use their usual letters")]

#[cfg(target_os = "linux")]
mod activation;
mod animcover;
mod app;
mod audio;
mod cache;
mod cleanup;
mod config;
mod cover3d;
#[cfg(debug_assertions)]
mod demo;
mod desktop;
mod discord;
mod download;
#[cfg(target_os = "linux")]
mod egl;
mod eq;
mod fsx;
mod http;
mod import;
mod ipc;
mod jam;
#[cfg(target_os = "linux")]
mod kwin;
mod link;
mod markdown;
mod login;
mod lyrics;
mod manifest;
mod lru;
#[cfg(target_os = "macos")]
mod macos;
mod model;
mod nav;
#[cfg(target_os = "linux")]
mod mpris;
mod net;
mod presence;
mod scrobble;
mod overlay;
mod system;
mod theme_file;
mod tidal;
mod transition;
mod ui;
mod update;
mod wake;
mod winamp;
#[cfg(target_os = "linux")]
mod xembed;

fn main() -> eframe::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,oxytide=info")).format_timestamp_millis().init();

    // a freshly updated copy starts a moment after the old one quits
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(ms) = args.iter().position(|a| a == "--delay-start").and_then(|i| args.get(i + 1)?.parse::<u64>().ok()) {
        std::thread::sleep(std::time::Duration::from_millis(ms.min(10_000)));
    }
    // only now: until the old process has quit, Windows keeps its file (`.old`) locked
    update::clean_up();

    // `oxytide --register`: add the menu entry and icon (and take over the old settings), then quit.
    // Handy after copying the program somewhere by hand.
    if std::env::args().any(|a| a == "--register") {
        desktop::set_link_handler(config::Settings::load().link_handler);
        #[cfg(windows)]
        desktop::windows::ensure_start_menu_entry();
        println!("Oxytide is registered in the application menu{}.", if cfg!(windows) { " (Start menu)" } else { "" });
        return Ok(());
    }

    // `oxytide <spotify/tidal link>`: hand over to a running instance if there is one.
    let link_arg = std::env::args().skip(1).find(|a| link::parse(a).is_some());
    // `--show`, `--play-pause`, `--next`, `--previous`, `--quit` (the launcher's actions)
    let command = std::env::args().skip(1).find_map(|a| ipc::command_of(&a));
    // screenshot runs (debug builds) stay out of a running instance's way
    let screenshot = cfg!(debug_assertions)
        && (std::env::var_os("OXYTIDE_SHOT").is_some() || std::env::var_os("OXYTIDE_DEMO").is_some());
    #[cfg(windows)]
    if std::env::args().any(|a| a == "--uninstall") {
        desktop::windows::uninstall();
        return Ok(());
    }
    if !screenshot {
        let message = command.map(str::to_string).or_else(|| link_arg.clone()).unwrap_or_else(|| "focus".into());
        if ipc::forward(&message) {
            return Ok(());
        }
        if command.is_some_and(|c| c != "show") {
            // nothing runs that could play, skip or end
            return Ok(());
        }
        #[cfg(windows)]
        if desktop::windows::install_if_needed() {
            return Ok(());
        }

        cleanup::spawn();
        let handler = config::Settings::load().link_handler;
        std::thread::spawn(move || {
            desktop::set_link_handler(handler);
            #[cfg(windows)]
            {
                desktop::windows::ensure_start_menu_entry();
                desktop::windows::register_uninstall();
            }
        });
    }

    #[cfg(unix)]
    watch_signals();
    #[cfg(target_os = "macos")]
    macos::listen_for_links();
    let mut app = match app::App::new(link_arg) {
        Ok(app) => app,
        Err(e) => {
            log::error!("could not start: {e:#}");
            return Err(eframe::Error::AppCreation(e.into()));
        }
    };
    let mut first = true;
    loop {
        let app_ref = &mut app;
        let result = eframe::run_native(
            "oxytide",
            native_options(),
            Box::new(move |cc| {
                app_ref.attach(cc);
                Ok(Box::new(app::Window::new(app_ref)))
            }),
        );
        if let Err(e) = result {
            // a later window that cannot open (the display is gone): end like a quit
            if first {
                return Err(e);
            }
            log::error!("could not open the window again: {e}");
            break;
        }
        first = false;
        #[cfg(target_os = "linux")]
        {
            app.release_closed_window();
            app.egl.release();
        }
        // closed to the tray: play on without a window until it is wanted again
        if app.quitting() || !app.run_closed() {
            break;
        }
    }
    app.finish();
    Ok(())
}

/// SIGTERM (logout, shutdown, `kill`), SIGINT and SIGHUP end the app as its Quit does: the
/// position is saved first.
#[cfg(unix)]
fn watch_signals() {
    let spawned = std::thread::Builder::new().name("oxytide-signals".into()).spawn(|| {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        rt.block_on(async {
            use tokio::signal::unix::{signal, SignalKind};
            let (Ok(mut term), Ok(mut int), Ok(mut hup)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt()), signal(SignalKind::hangup())) else { return };
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
                _ = hup.recv() => {}
            }
            log::info!("asked to quit by a signal");
            wake::request_quit();
        });
    });
    if let Err(e) = spawned {
        log::warn!("signals are not watched: {e}");
    }
}

fn native_options() -> eframe::NativeOptions {
    #[allow(unused_mut)]
    let mut size = [1080.0, 720.0];
    // debug builds: `OXYTIDE_SIZE=1440x900` for screenshots
    #[cfg(debug_assertions)]
    if let Some((w, h)) = std::env::var("OXYTIDE_SIZE").ok().as_deref().and_then(|v| v.split_once('x')) {
        if let (Ok(w), Ok(h)) = (w.parse::<f32>(), h.parse::<f32>()) {
            size = [w, h];
        }
    }
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size(size)
        .with_min_inner_size([960.0, 600.0])
        .with_title("Oxytide")
        .with_app_id("oxytide");
    if let Some(icon) = app_icon() {
        viewport = viewport.with_icon(icon);
    }
    // Without vsync: drawing on Wayland would otherwise wait while the compositor does not show
    // the window (minimised), and with it everything else the frame does. `App::update` limits
    // the frame rate instead.
    let vsync = !app::on_wayland();
    eframe::NativeOptions { viewport, vsync, ..Default::default() }
}

/// The window/taskbar icon.
fn app_icon() -> Option<eframe::egui::IconData> {
    let image = image::load_from_memory(desktop::ICON_PNG).ok()?.to_rgba8();
    let (width, height) = image.dimensions();
    Some(eframe::egui::IconData { rgba: image.into_raw(), width, height })
}

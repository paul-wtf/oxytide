//! The Winamp look: the main window, the equalizer and the playlist of Winamp 2, one under the
//! other in a window without frame, drawn from a classic skin pixel for pixel.
//!
//! On Wayland a program cannot place its windows, so the three parts cannot be separate windows
//! that snap together as on Windows: they stay docked, as Winamp starts out. The parts can be
//! hidden (EQ and PL buttons) and the main window rolled up to its title bar.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2, Color32, Pos2, Rect, Vec2};

use super::{open_url, App};
use crate::config::{RepeatMode, VisMode};
use crate::model::format_duration;
use crate::winamp::{self, sprites as s, ListColors, Sheet, Skin, Sprite};

const W: f32 = 275.0;
const MAIN_H: f32 = 116.0;
const SHADE_H: f32 = 14.0;
const EQ_H: f32 = 116.0;
const PL_H: f32 = 232.0;
/// The playlist's rows and the area they are in.
const ROW_H: f32 = 13.0;
const LIST_TOP: f32 = 20.0;
const LIST_H: f32 = PL_H - 58.0;
const VISIBLE_ROWS: usize = (LIST_H / ROW_H) as usize;
/// Bars of the spectrum: 3 pixels and a gap each.
const BARS: usize = 19;
/// A second press this soon on the same thing is a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    Main,
    Eq,
    Pl,
}

/// The playlist's buttons with menus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Menu {
    Add,
    Rem,
    Sel,
    Misc,
    List,
}

impl Menu {
    const ALL: [Menu; 5] = [Menu::Add, Menu::Rem, Menu::Sel, Menu::Misc, Menu::List];

    fn button_x(self) -> f32 {
        match self {
            Menu::Add => 14.0,
            Menu::Rem => 43.0,
            Menu::Sel => 72.0,
            Menu::Misc => 101.0,
            Menu::List => 229.0,
        }
    }

    /// The menu's bar and its entries from the top (normal, pointed at).
    fn sprites(self) -> (Sprite, Vec<[Sprite; 2]>) {
        match self {
            Menu::Add => (s::PL_ADD_MENU.0, s::PL_ADD_MENU.1.to_vec()),
            Menu::Rem => (s::PL_REM_MENU.0, s::PL_REM_MENU.1.to_vec()),
            Menu::Sel => (s::PL_SEL_MENU.0, s::PL_SEL_MENU.1.to_vec()),
            Menu::Misc => (s::PL_MISC_MENU.0, s::PL_MISC_MENU.1.to_vec()),
            Menu::List => (s::PL_LIST_MENU.0, s::PL_LIST_MENU.1.to_vec()),
        }
    }

    fn entries(self) -> usize {
        if self == Menu::Rem { 4 } else { 3 }
    }

    /// Where the entries are: they rise from the button.
    fn area(self) -> (f32, f32, f32) {
        let height = self.entries() as f32 * 18.0;
        (self.button_x(), PL_H - 12.0 - height, height)
    }
}

/// What the pointer is on.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    /// A title bar: moves the window, a double click on the main one rolls it up.
    Title(Part),
    /// Anywhere else that is not a control: moves the window too.
    Body,
    Options,
    Minimize,
    Shade,
    Close,
    /// O, A, I, D, V.
    Clutter(u8),
    /// Previous, play, pause, stop, next, eject.
    Transport(u8),
    Shuffle,
    Repeat,
    EqToggle,
    PlToggle,
    Position,
    Volume,
    Balance,
    Time,
    Vis,
    EqOn,
    EqAuto,
    EqPresets,
    EqClose,
    /// 0 the preamp, 1 … 10 the bands.
    EqSlider(u8),
    PlClose,
    PlRow(usize),
    PlScroll,
    PlMenu(Menu),
    PlEntry(Menu, u8),
}

fn inside(x: f32, y: f32, rx: f32, ry: f32, rw: f32, rh: f32) -> bool {
    x >= rx && y >= ry && x < rx + rw && y < ry + rh
}

/// Where the three parts are, from the top.
#[derive(Clone, Copy)]
struct Layout {
    shade: bool,
    eq: Option<f32>,
    pl: Option<f32>,
    height: f32,
}

impl Layout {
    fn of(cfg: &crate::config::WinampSettings) -> Self {
        let mut y = if cfg.shade { SHADE_H } else { MAIN_H };
        let eq = cfg.equalizer.then(|| {
            let at = y;
            y += EQ_H;
            at
        });
        let pl = cfg.playlist.then(|| {
            let at = y;
            y += PL_H;
            at
        });
        Self { shade: cfg.shade, eq, pl, height: y }
    }
}

/// The Winamp look while it is shown: the skin on the graphics card and what is going on.
pub(super) struct WinampView {
    textures: Vec<egui::TextureHandle>,
    sizes: Vec<[usize; 2]>,
    nums_ex: bool,
    vis_colors: [Color32; 24],
    graph_colors: [Color32; 19],
    list: ListColors,
    skin_name: String,
    held: Option<Hit>,
    active: Part,
    menu: Option<Menu>,
    options_at: Option<Pos2>,
    presets_at: Option<Pos2>,
    /// How far down an open menu reaches (points): the window grows for it while it is open,
    /// as a menu cannot go past the window here.
    menu_bottom: f32,
    seek_to: Option<f64>,
    message: Option<(String, Instant)>,
    marquee_text: String,
    /// Since when the marquee shows its text (it scrolls from there); the paused clock
    /// blinks by it too.
    marquee_since: Instant,
    bars: [f32; BARS],
    peaks: [f32; BARS],
    peak_speed: [f32; BARS],
    selected: Vec<bool>,
    anchor: Option<usize>,
    scroll: usize,
    scroll_rest: f32,
    last_press: Option<(Hit, Instant)>,
    stopped: bool,
    /// The window's size and whether it was maximised before, to go back to.
    restore: (Vec2, bool),
    applied: Option<SizeAsked>,
    shown_track: Option<u64>,
}

impl WinampView {
    fn new(ctx: &egui::Context, skin: Skin, restore: (Vec2, bool)) -> Self {
        let mut view = Self {
            textures: Vec::new(),
            sizes: Vec::new(),
            nums_ex: true,
            vis_colors: crate::winamp::builtin::VIS,
            graph_colors: [Color32::WHITE; 19],
            list: crate::winamp::builtin::LIST,
            skin_name: String::new(),
            held: None,
            active: Part::Main,
            menu: None,
            options_at: None,
            presets_at: None,
            menu_bottom: 0.0,
            seek_to: None,
            message: None,
            marquee_text: String::new(),
            marquee_since: Instant::now(),
            bars: [0.0; BARS],
            peaks: [0.0; BARS],
            peak_speed: [0.0; BARS],
            selected: Vec::new(),
            anchor: None,
            scroll: 0,
            scroll_rest: 0.0,
            last_press: None,
            stopped: false,
            restore,
            applied: None,
            shown_track: None,
        };
        view.set_skin(ctx, skin);
        view
    }

    fn set_skin(&mut self, ctx: &egui::Context, skin: Skin) {
        let eq = &skin.sheets[Sheet::Eqmain.index()];
        let colours = s::EQ_GRAPH_COLORS;
        let builtin = crate::winamp::builtin::sheet(Sheet::Eqmain);
        self.graph_colors = std::array::from_fn(|i| {
            let (x, y) = (usize::from(colours.x), usize::from(colours.y) + i);
            let pick = |image: &egui::ColorImage| (x < image.size[0] && y < image.size[1]).then(|| image.pixels[y * image.size[0] + x]);
            pick(eq).or_else(|| pick(&builtin)).unwrap_or(Color32::WHITE)
        });
        self.nums_ex = skin.nums_ex;
        self.vis_colors = skin.vis;
        self.list = skin.list;
        self.skin_name = skin.name;
        self.sizes = skin.sheets.iter().map(|i| i.size).collect();
        self.textures = skin
            .sheets
            .into_iter()
            .enumerate()
            .map(|(i, image)| ctx.load_texture(format!("winamp-sheet-{i}"), image, egui::TextureOptions::NEAREST))
            .collect();
    }

    /// Screenshots: the options menu open.
    #[cfg(debug_assertions)]
    pub(super) fn show_options(&mut self, at: Pos2) {
        self.options_at = Some(at);
    }

    /// A click on a row: alone, added (Ctrl) or a range from the last (Shift).
    fn select_row(&mut self, row: usize, modifiers: egui::Modifiers) {
        match self.anchor {
            Some(anchor) if modifiers.shift => {
                if !modifiers.command {
                    self.selected.fill(false);
                }
                for i in anchor.min(row)..=anchor.max(row) {
                    if let Some(s) = self.selected.get_mut(i) {
                        *s = true;
                    }
                }
            }
            _ if modifiers.command => {
                if let Some(s) = self.selected.get_mut(row) {
                    *s = !*s;
                }
                self.anchor = Some(row);
            }
            _ => {
                self.selected.fill(false);
                if let Some(s) = self.selected.get_mut(row) {
                    *s = true;
                }
                self.anchor = Some(row);
            }
        }
    }

    /// What is at (x, y), in skin pixels.
    fn hit(&self, layout: Layout, x: f32, y: f32, rows: usize) -> Option<Hit> {
        if !(0.0..W).contains(&x) || y < 0.0 || y >= layout.height {
            return None;
        }
        if let Some(top) = layout.pl.filter(|top| y >= *top) {
            return Some(self.hit_playlist(x, y - top, rows));
        }
        if let Some(top) = layout.eq.filter(|top| y >= *top) {
            return Some(hit_equalizer(x, y - top));
        }
        Some(if layout.shade { hit_shaded(x, y) } else { hit_main(x, y) })
    }

    fn hit_playlist(&self, x: f32, y: f32, rows: usize) -> Hit {
        if let Some(menu) = self.menu {
            let (mx, top, height) = menu.area();
            if inside(x, y, mx, top, 22.0, height) {
                return Hit::PlEntry(menu, ((y - top) / 18.0) as u8);
            }
        }
        if y < LIST_TOP {
            return if inside(x, y, 264.0, 3.0, 9.0, 9.0) { Hit::PlClose } else { Hit::Title(Part::Pl) };
        }
        if inside(x, y, 12.0, LIST_TOP, 243.0, LIST_H) {
            let row = self.scroll + ((y - LIST_TOP) / ROW_H) as usize;
            return if row < rows { Hit::PlRow(row) } else { Hit::Body };
        }
        if inside(x, y, 255.0, LIST_TOP, 20.0, LIST_H) {
            return Hit::PlScroll;
        }
        if y >= PL_H - 38.0 {
            for menu in Menu::ALL {
                if inside(x, y, menu.button_x(), PL_H - 30.0, 22.0, 18.0) {
                    return Hit::PlMenu(menu);
                }
            }
            let (cx, cy) = (125.0, PL_H - 38.0 + 22.0);
            for (i, (dx, w)) in [(3.0, 7.0), (10.0, 8.0), (18.0, 10.0), (28.0, 9.0), (37.0, 8.0), (45.0, 10.0)].into_iter().enumerate() {
                if inside(x, y, cx + dx, cy, w, 10.0) {
                    return Hit::Transport(i as u8);
                }
            }
        }
        Hit::Body
    }
}

fn title_buttons(x: f32, y: f32) -> Option<Hit> {
    [(6.0, Hit::Options), (244.0, Hit::Minimize), (254.0, Hit::Shade), (264.0, Hit::Close)]
        .into_iter()
        .find(|(bx, _)| inside(x, y, *bx, 3.0, 9.0, 9.0))
        .map(|(_, hit)| hit)
}

fn hit_main(x: f32, y: f32) -> Hit {
    if y < 14.0 {
        return title_buttons(x, y).unwrap_or(Hit::Title(Part::Main));
    }
    if inside(x, y, 10.0, 22.0, 8.0, 43.0) {
        let r = y - 22.0;
        return Hit::Clutter(if r < 11.0 { 0 } else if r < 18.0 { 1 } else if r < 25.0 { 2 } else if r < 33.0 { 3 } else { 4 });
    }
    let areas: [((f32, f32, f32, f32), Hit); 15] = [
        ((24.0, 43.0, 76.0, 16.0), Hit::Vis),
        ((36.0, 26.0, 63.0, 13.0), Hit::Time),
        ((16.0, 88.0, 23.0, 18.0), Hit::Transport(0)),
        ((39.0, 88.0, 23.0, 18.0), Hit::Transport(1)),
        ((62.0, 88.0, 23.0, 18.0), Hit::Transport(2)),
        ((85.0, 88.0, 23.0, 18.0), Hit::Transport(3)),
        ((108.0, 88.0, 22.0, 18.0), Hit::Transport(4)),
        ((136.0, 89.0, 22.0, 16.0), Hit::Transport(5)),
        ((164.0, 89.0, 47.0, 15.0), Hit::Shuffle),
        ((210.0, 89.0, 28.0, 15.0), Hit::Repeat),
        ((219.0, 58.0, 23.0, 12.0), Hit::EqToggle),
        ((242.0, 58.0, 23.0, 12.0), Hit::PlToggle),
        ((16.0, 72.0, 248.0, 10.0), Hit::Position),
        ((107.0, 57.0, 68.0, 13.0), Hit::Volume),
        ((177.0, 57.0, 38.0, 13.0), Hit::Balance),
    ];
    areas
        .into_iter()
        .find(|((rx, ry, rw, rh), _)| inside(x, y, *rx, *ry, *rw, *rh))
        .map_or(Hit::Body, |(_, hit)| hit)
}

fn hit_shaded(x: f32, y: f32) -> Hit {
    if let Some(hit) = title_buttons(x, y) {
        return hit;
    }
    for (i, (bx, w)) in [(169.0, 7.0), (177.0, 8.0), (185.0, 10.0), (194.0, 9.0), (203.0, 8.0), (211.0, 10.0)].into_iter().enumerate() {
        if inside(x, y, bx, 2.0, w, 10.0) {
            return Hit::Transport(i as u8);
        }
    }
    if inside(x, y, 226.0, 4.0, 17.0, 7.0) {
        return Hit::Position;
    }
    if inside(x, y, 125.0, 2.0, 32.0, 10.0) {
        return Hit::Time;
    }
    Hit::Title(Part::Main)
}

fn hit_equalizer(x: f32, y: f32) -> Hit {
    if y < 14.0 {
        return if inside(x, y, 264.0, 3.0, 9.0, 9.0) { Hit::EqClose } else { Hit::Title(Part::Eq) };
    }
    if inside(x, y, 14.0, 18.0, 26.0, 12.0) {
        return Hit::EqOn;
    }
    if inside(x, y, 40.0, 18.0, 32.0, 12.0) {
        return Hit::EqAuto;
    }
    if inside(x, y, 217.0, 18.0, 44.0, 12.0) {
        return Hit::EqPresets;
    }
    if inside(x, y, 21.0, 38.0, 14.0, 63.0) {
        return Hit::EqSlider(0);
    }
    for i in 0..10u8 {
        if inside(x, y, 78.0 + 18.0 * f32::from(i), 38.0, 14.0, 63.0) {
            return Hit::EqSlider(i + 1);
        }
    }
    Hit::Body
}

fn part_of(hit: Hit, layout: Layout, y: f32) -> Part {
    match hit {
        Hit::Title(part) => part,
        _ if layout.pl.is_some_and(|t| y >= t) => Part::Pl,
        _ if layout.eq.is_some_and(|t| y >= t) => Part::Eq,
        _ => Part::Main,
    }
}

/// Draws sprites at skin pixels.
struct Pen<'a> {
    painter: &'a egui::Painter,
    textures: &'a [egui::TextureHandle],
    sizes: &'a [[usize; 2]],
    origin: Pos2,
    px: f32,
}

impl Pen<'_> {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.origin + vec2(x * self.px, y * self.px)
    }

    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(self.at(x, y), vec2(w * self.px, h * self.px))
    }

    fn sprite(&self, sp: Sprite, x: f32, y: f32) {
        self.part(sp, 0, 0, sp.w, sp.h, x, y);
    }

    /// A piece of a sprite (`w` × `h` from `dx`, `dy` in it); what lies outside the skin's
    /// bitmap is left out.
    #[allow(clippy::too_many_arguments, reason = "a sprite, a piece of it and where it goes")]
    fn part(&self, sp: Sprite, dx: u16, dy: u16, w: u16, h: u16, x: f32, y: f32) {
        let (Some(&[sw, sh]), Some(texture)) = (self.sizes.get(sp.sheet.index()), self.textures.get(sp.sheet.index())) else { return };
        let (sx, sy) = (usize::from(sp.x + dx), usize::from(sp.y + dy));
        if sx >= sw || sy >= sh {
            return;
        }
        let (w, h) = (usize::from(w).min(sw - sx), usize::from(h).min(sh - sy));
        let uv = Rect::from_min_max(
            pos2(sx as f32 / sw as f32, sy as f32 / sh as f32),
            pos2((sx + w) as f32 / sw as f32, (sy + h) as f32 / sh as f32),
        );
        self.painter.image(texture.id(), self.rect(x, y, w as f32, h as f32), uv, Color32::WHITE);
    }

    /// A filled box with hard edges (a rectangle shape would be feathered, and a single
    /// pixel of it nearly invisible).
    fn fill(&self, x: f32, y: f32, w: f32, h: f32, colour: Color32) {
        let mut mesh = egui::Mesh::default();
        mesh.add_colored_rect(self.rect(x, y, w, h), colour);
        self.painter.add(egui::Shape::mesh(mesh));
    }

    /// Text in the skin's font (`text.bmp`), 5 pixels a character.
    fn text(&self, x: f32, y: f32, text: &str) {
        for (i, ch) in text.chars().enumerate() {
            let (col, row) = winamp::glyph(ch).unwrap_or((30, 0));
            self.sprite(Sprite { sheet: Sheet::Text, x: col * 5, y: row * 6, w: 5, h: 6 }, x + i as f32 * 5.0, y);
        }
    }

    fn digit(&self, d: u16, x: f32, y: f32) {
        self.sprite(Sprite { sheet: Sheet::Numbers, x: d * 9, y: 0, w: 9, h: 13 }, x, y);
    }
}

/// Minutes and seconds as Winamp shows them: (tens of minutes, minutes, tens, seconds).
fn clock(secs: f64) -> [u16; 4] {
    let total = secs.max(0.0) as u64;
    let minutes = (total / 60).min(99);
    let seconds = total % 60;
    [(minutes / 10) as u16, (minutes % 10) as u16, (seconds / 10) as u16, (seconds % 10) as u16]
}

/// "1:02:03" or "2:03".
fn long_duration(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

/// How high the bars of the spectrum stand (0 … 16) for the analyser's bins.
fn spectrum_bars(bins: &[f32]) -> [f32; BARS] {
    std::array::from_fn(|b| {
        let lo = b * bins.len() / BARS;
        let hi = ((b + 1) * bins.len() / BARS).max(lo + 1).min(bins.len());
        let db = bins[lo..hi].iter().copied().fold(-100.0_f32, f32::max);
        ((db + 72.0) / 66.0 * 16.0).clamp(0.0, 16.0)
    })
}

impl App {
    /// Show the Winamp look instead of Oxytide's.
    pub(super) fn enter_winamp(&mut self, ctx: &egui::Context) {
        if self.winamp.is_some() {
            return;
        }
        let skin = match load_skin(&self.cfg.winamp.skin) {
            Ok(skin) => skin,
            Err(e) => {
                self.toast(format!("The skin could not be opened ({}); Oxytide's own is used.", crate::http::describe(&e)));
                self.cfg.winamp.skin.clear();
                Skin::builtin()
            }
        };
        let (size, maximized) = ctx.input(|i| (i.viewport().inner_rect.map(|r| r.size()), i.viewport().maximized.unwrap_or(false)));
        let mut view = WinampView::new(ctx, skin, (size.unwrap_or(vec2(1080.0, 720.0)), maximized));
        view.scroll = self.queue_index.saturating_sub(VISIBLE_ROWS / 2);
        if maximized {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
        if self.cfg.winamp.on_top {
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(window_level(true)));
        }
        self.eq_shared.set_balance(self.cfg.winamp.balance);
        self.settings_open = false;
        self.profile_menu_open = false;
        self.now_open = false;
        self.winamp = Some(Box::new(view));
        if !self.cfg.winamp.enabled {
            self.cfg.winamp.enabled = true;
            self.touch();
        }
    }

    /// Back to Oxytide's look (`remember`: it is still on for the next start).
    pub(super) fn leave_winamp(&mut self, ctx: &egui::Context, remember: bool) {
        let Some(view) = self.winamp.take() else { return };
        self.eq_shared.set_balance(0.0);
        let (size, maximized) = view.restore;
        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(window_level(false)));
        ctx.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(Vec2::INFINITY));
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(vec2(960.0, 600.0)));
        if maximized {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        } else {
            // asked for until the window has it (see `ask_size`)
            let size = size.max(vec2(960.0, 600.0));
            self.winamp_unsize = Some((size, None));
            self.restore_size(ctx);
        }
        if !remember && self.cfg.winamp.enabled {
            self.cfg.winamp.enabled = false;
            self.touch();
        }
    }

    /// After the Winamp look: the window's own size again, asked for until it has it.
    pub(super) fn restore_size(&mut self, ctx: &egui::Context) {
        let Some((size, mut asked)) = self.winamp_unsize else { return };
        if ask_size(ctx, size, &mut asked) {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        }
        // the desktop's answer comes a moment later: watched for a while after the size is right
        let right = (ctx.screen_rect().size() - size).abs().max_elem() <= 0.5;
        let done = asked.is_some_and(|(_, at, tries)| tries >= TRIES || (right && at.elapsed() > Duration::from_millis(1500)));
        self.winamp_unsize = (!done).then_some((size, asked));
    }

    /// One frame of the Winamp look.
    pub(super) fn winamp_frame(&mut self, ctx: &egui::Context) {
        let Some(mut view) = self.winamp.take() else { return };
        let mut leave = false;
        self.winamp_unsize = None;
        self.take_picked_skin(ctx, &mut view);
        self.dropped_skins(ctx, &mut view);

        // one skin pixel is a whole number of screen pixels
        let ppp = ctx.pixels_per_point();
        let scale = (ppp + 0.25).floor().max(1.0) * if self.cfg.winamp.double { 2.0 } else { 1.0 };
        let px = scale / ppp;
        let layout = Layout::of(&self.cfg.winamp);
        let size = vec2(W * px, (layout.height * px).max((view.menu_bottom + 4.0).min(640.0)).round());
        if ask_size(ctx, size, &mut view.applied) {
            ctx.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(Vec2::INFINITY));
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(size));
            ctx.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(size));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        }
        if self.playing {
            view.stopped = false;
        }
        let rows = self.queue.len();
        view.selected.resize(rows, false);
        view.scroll = view.scroll.min(rows.saturating_sub(VISIBLE_ROWS));
        // a new song: the list follows it when it was in view before
        let track = self.current.as_ref().map(|t| t.id);
        if track != view.shown_track {
            view.shown_track = track;
            if self.queue_index < view.scroll || self.queue_index >= view.scroll + VISIBLE_ROWS {
                view.scroll = self.queue_index.saturating_sub(VISIBLE_ROWS / 2).min(rows.saturating_sub(VISIBLE_ROWS));
            }
        }

        let origin = ctx.screen_rect().min;
        let (pointer, pressed, released, down, secondary, wheel, modifiers) = ctx.input(|i| {
            (i.pointer.hover_pos(), i.pointer.primary_pressed(), i.pointer.primary_released(), i.pointer.primary_down(), i.pointer.secondary_pressed(), i.raw_scroll_delta.y, i.modifiers)
        });
        let on_menu = ctx.is_pointer_over_area();
        let at = pointer.map(|p| ((p.x - origin.x) / px, (p.y - origin.y) / px));
        let over = at.and_then(|(x, y)| view.hit(layout, x, y, rows));

        if !on_menu {
            if pressed {
                view.options_at = None;
                view.presets_at = None;
                let now = Instant::now();
                let double = over.is_some() && view.last_press.is_some_and(|(h, t)| Some(h) == over && now.duration_since(t) < DOUBLE_CLICK);
                view.last_press = over.map(|h| (h, now));
                if let (Some(hit), Some((_, y))) = (over, at) {
                    view.active = part_of(hit, layout, y);
                }
                if !matches!(over, Some(Hit::PlMenu(_) | Hit::PlEntry(..))) {
                    view.menu = None;
                }
                match over {
                    Some(Hit::Title(Part::Main)) if double => {
                        self.cfg.winamp.shade = !self.cfg.winamp.shade;
                        self.touch();
                    }
                    Some(Hit::Title(_) | Hit::Body) => ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag),
                    Some(Hit::PlRow(row)) => {
                        view.select_row(row, modifiers);
                        if double {
                            self.queue_jump(row);
                        }
                        view.held = over;
                    }
                    Some(Hit::PlMenu(menu)) => {
                        view.menu = if view.menu == Some(menu) { None } else { Some(menu) };
                        view.held = over;
                    }
                    Some(hit) => view.held = Some(hit),
                    None => {}
                }
            }
            if secondary && over.is_some() {
                view.options_at = pointer;
            }
            if wheel != 0.0 && at.is_some_and(|(_, y)| layout.pl.is_some_and(|t| y >= t)) {
                view.scroll_rest -= wheel / (ROW_H * px);
                let steps = view.scroll_rest.trunc();
                view.scroll_rest -= steps;
                view.scroll = (view.scroll as f32 + steps).clamp(0.0, rows.saturating_sub(VISIBLE_ROWS) as f32) as usize;
            }
        }
        if down {
            if let Some((x, y)) = at {
                self.winamp_drag(&mut view, layout, x, y);
            }
        }
        if released {
            match view.held.take() {
                Some(Hit::Position) => {
                    if let Some(to) = view.seek_to.take() {
                        self.seek(to);
                    }
                }
                Some(Hit::PlMenu(menu)) => {
                    // pressed on the button and let go on an entry: that entry
                    if let Some(Hit::PlEntry(m, i)) = over.filter(|_| !on_menu) {
                        view.menu = None;
                        leave |= self.menu_entry(&mut view, m, i, ctx);
                    } else if over != Some(Hit::PlMenu(menu)) {
                        view.menu = None;
                    }
                }
                Some(Hit::PlEntry(m, i)) if over == Some(Hit::PlEntry(m, i)) => {
                    view.menu = None;
                    leave |= self.menu_entry(&mut view, m, i, ctx);
                }
                Some(hit) if Some(hit) == over && !on_menu => leave |= self.winamp_click(&mut view, hit, ctx, pointer),
                _ => {}
            }
        }
        leave |= self.winamp_keys(ctx, &mut view);

        // the visualisation
        let dt = ctx.input(|i| i.stable_dt).min(0.1);
        #[allow(unused_mut)]
        let mut target = if self.playing && self.cfg.winamp.vis == VisMode::Spectrum { spectrum_bars(&self.eq_shared.spectrum()) } else { [0.0; BARS] };
        // screenshots: a made-up spectrum (the demo plays nothing)
        #[cfg(debug_assertions)]
        if self.shot.play {
            target = std::array::from_fn(|b| (13.0 - b as f32 * 0.45 + ((b * 7) % 5) as f32).clamp(1.0, 16.0));
        }
        #[allow(clippy::needless_range_loop, reason = "four arrays move in step")]
        for b in 0..BARS {
            view.bars[b] = if target[b] > view.bars[b] { target[b] } else { (view.bars[b] - dt * 45.0).max(target[b]) };
            if view.bars[b] >= view.peaks[b] {
                view.peaks[b] = view.bars[b];
                view.peak_speed[b] = 0.0;
            } else {
                view.peak_speed[b] += dt * 40.0;
                view.peaks[b] = (view.peaks[b] - view.peak_speed[b] * dt).max(view.bars[b]);
            }
        }

        let text = self.marquee(&view);
        if text != view.marquee_text {
            view.marquee_text = text;
            view.marquee_since = Instant::now();
        }

        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::BLACK)).show(ctx, |ui| {
            let pen = Pen { painter: ui.painter(), textures: &view.textures, sizes: &view.sizes, origin, px };
            self.draw_main(&pen, &view, layout, focused);
            if let Some(top) = layout.eq {
                self.draw_equalizer(&pen, &view, top, focused);
            }
            if let Some(top) = layout.pl {
                self.draw_playlist(&pen, &view, top, focused, over);
            }
        });
        leave |= self.winamp_menus(ctx, &mut view);

        let busy = self.playing || view.held.is_some() || view.marquee_text.chars().count() * 5 > 154;
        ctx.request_repaint_after(Duration::from_millis(if busy { 33 } else { 250 }));
        self.winamp = Some(view);
        if leave {
            self.leave_winamp(ctx, false);
        }
    }

    /// The pointer moves with the button held: sliders follow it.
    fn winamp_drag(&mut self, view: &mut WinampView, layout: Layout, x: f32, y: f32) {
        match view.held {
            Some(Hit::Volume) => {
                let v = ((x - 107.0 - 7.0) / 54.0).clamp(0.0, 1.0);
                self.set_volume(v);
                view.message = Some((format!("volume: {}%", (v * 100.0).round()), Instant::now()));
            }
            Some(Hit::Balance) => {
                let mut b = ((x - 177.0 - 7.0) / 24.0 * 2.0 - 1.0).clamp(-1.0, 1.0);
                // the middle holds on
                if b.abs() < 0.12 {
                    b = 0.0;
                }
                self.cfg.winamp.balance = b;
                self.eq_shared.set_balance(b);
                self.touch();
                let pct = (b.abs() * 100.0).round();
                let text = if b == 0.0 { "balance: center".to_string() } else if b < 0.0 { format!("balance: {pct}% left") } else { format!("balance: {pct}% right") };
                view.message = Some((text, Instant::now()));
            }
            Some(Hit::Position) if self.duration > 0.0 && self.current.is_some() => {
                let frac = if layout.shade { ((x - 226.0 - 1.5) / 14.0).clamp(0.0, 1.0) } else { ((x - 16.0 - 14.5) / 219.0).clamp(0.0, 1.0) };
                let to = f64::from(frac) * self.duration;
                view.seek_to = Some(to);
                let percent = (frac * 100.0).round();
                view.message = Some((format!("seek to: {}/{} ({percent}%)", format_duration(to), format_duration(self.duration)), Instant::now()));
            }
            Some(Hit::EqSlider(i)) => {
                let Some(top) = layout.eq else { return };
                let value = (1.0 - (y - top - 38.0 - 5.5) / 52.0).clamp(0.0, 1.0);
                // the middle holds on, as in Winamp
                let mut db = (value * 2.0 - 1.0) * 12.0;
                if db.abs() < 0.6 {
                    db = 0.0;
                }
                if i == 0 {
                    self.cfg.eq.preamp_db = db;
                } else if let Some(band) = self.cfg.eq.bands.get_mut(usize::from(i) - 1) {
                    band.gain_db = db;
                }
                self.eq_shared.update(&self.cfg.eq);
                self.touch();
                let name = if i == 0 { "preamp".to_string() } else { eq_label(self.cfg.eq.bands[usize::from(i) - 1].freq) };
                view.message = Some((format!("eq: {name}: {db:+.1} db"), Instant::now()));
            }
            Some(Hit::PlScroll) => {
                let Some(top) = layout.pl else { return };
                let span = LIST_H - 18.0;
                let frac = ((y - top - LIST_TOP - 9.0) / span).clamp(0.0, 1.0);
                view.scroll = (frac * self.queue.len().saturating_sub(VISIBLE_ROWS) as f32).round() as usize;
            }
            _ => {}
        }
    }

    /// A control was clicked. True: back to Oxytide's look.
    fn winamp_click(&mut self, view: &mut WinampView, hit: Hit, ctx: &egui::Context, pointer: Option<Pos2>) -> bool {
        match hit {
            Hit::Options | Hit::Clutter(0) => view.options_at = pointer,
            Hit::Minimize => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
            Hit::Shade => {
                self.cfg.winamp.shade = !self.cfg.winamp.shade;
                self.touch();
            }
            Hit::Close => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Hit::Clutter(1) => {
                self.cfg.winamp.on_top = !self.cfg.winamp.on_top;
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(window_level(self.cfg.winamp.on_top)));
                self.touch();
            }
            Hit::Clutter(3) => {
                self.cfg.winamp.double = !self.cfg.winamp.double;
                self.touch();
            }
            Hit::Clutter(4) | Hit::Vis => {
                self.cfg.winamp.vis = match self.cfg.winamp.vis {
                    VisMode::Spectrum => VisMode::Oscilloscope,
                    VisMode::Oscilloscope => VisMode::Off,
                    VisMode::Off => VisMode::Spectrum,
                };
                self.touch();
            }
            Hit::Transport(i) => return self.transport(view, i),
            Hit::Shuffle => self.toggle_shuffle(),
            Hit::Repeat => self.set_repeat(if self.repeat_mode() == RepeatMode::Off { RepeatMode::All } else { RepeatMode::Off }),
            Hit::EqToggle | Hit::EqClose => {
                self.cfg.winamp.equalizer = !self.cfg.winamp.equalizer;
                self.touch();
            }
            Hit::PlToggle | Hit::PlClose => {
                self.cfg.winamp.playlist = !self.cfg.winamp.playlist;
                self.touch();
            }
            Hit::Time => {
                self.cfg.winamp.remaining = !self.cfg.winamp.remaining;
                self.touch();
            }
            Hit::EqOn => {
                self.cfg.eq.enabled = !self.cfg.eq.enabled;
                self.eq_shared.update(&self.cfg.eq);
                self.touch();
            }
            Hit::EqAuto => {
                self.cfg.eq.auto_headroom = !self.cfg.eq.auto_headroom;
                self.eq_shared.update(&self.cfg.eq);
                self.touch();
            }
            Hit::EqPresets => view.presets_at = pointer,
            _ => {}
        }
        false
    }

    /// Previous, play, pause, stop, next, eject. True: back to Oxytide's look (eject: pick
    /// music there).
    fn transport(&mut self, view: &mut WinampView, button: u8) -> bool {
        match button {
            0 => self.previous(),
            1 => {
                if self.current.is_none() {
                    return true;
                }
                if self.finished {
                    self.start_current();
                } else if view.stopped || !self.playing {
                    self.toggle_play();
                } else {
                    // Winamp's play while playing: from the start
                    self.seek(0.0);
                }
                view.stopped = false;
            }
            2 => {
                if !view.stopped {
                    self.toggle_play();
                }
            }
            3 => {
                if self.playing {
                    self.toggle_play();
                }
                if self.current.is_some() {
                    self.seek(0.0);
                }
                view.stopped = true;
            }
            4 => self.advance(false),
            _ => return true,
        }
        false
    }

    /// Take songs out of the list (never the one playing).
    fn remove_rows(&mut self, view: &mut WinampView, remove: impl Fn(usize, bool) -> bool) {
        let doomed: Vec<usize> = (0..self.queue.len()).filter(|&i| remove(i, view.selected.get(i).copied().unwrap_or(false))).collect();
        for i in doomed.into_iter().rev() {
            self.queue_remove(i);
        }
        view.selected = vec![false; self.queue.len()];
        view.anchor = None;
    }

    /// An entry of a playlist menu. True: back to Oxytide's look.
    fn menu_entry(&mut self, view: &mut WinampView, menu: Menu, entry: u8, ctx: &egui::Context) -> bool {
        match (menu, entry) {
            // adding songs and opening lists happens in Oxytide's look
            (Menu::Add, _) | (Menu::List, 2) => return true,
            (Menu::Rem, 1) | (Menu::List, 0) => self.remove_rows(view, |_, _| true),
            (Menu::Rem, 2) => self.remove_rows(view, |_, selected| !selected),
            (Menu::Rem, 3) => self.remove_rows(view, |_, selected| selected),
            (Menu::Sel, 0) => view.selected.iter_mut().for_each(|s| *s = !*s),
            (Menu::Sel, 1) => view.selected.fill(false),
            (Menu::Sel, 2) => view.selected.fill(true),
            (Menu::Misc, 0) => self.sort_queue(view),
            (Menu::Misc, 2) => view.options_at = ctx.input(|i| i.pointer.hover_pos()),
            _ => {}
        }
        false
    }

    /// The list sorted by artist and title; the song that plays stays the one that plays.
    fn sort_queue(&mut self, view: &mut WinampView) {
        // a jam's queue is everyone's: it is not sorted for one of them
        if self.queue.len() < 2 || self.in_jam() {
            return;
        }
        let mut items: Vec<(usize, crate::model::Track)> = std::mem::take(&mut self.queue).into_iter().enumerate().collect();
        items.sort_by_cached_key(|(_, t)| (t.artist_name().to_lowercase(), t.title.to_lowercase()));
        self.queue_index = items.iter().position(|(i, _)| *i == self.queue_index).unwrap_or(0);
        self.queue = items.into_iter().map(|(_, t)| t).collect();
        if self.cfg.shuffle {
            self.rebuild_shuffle(self.queue_index);
        }
        view.selected = vec![false; self.queue.len()];
        view.anchor = None;
    }

    /// Winamp's keys. True: back to Oxytide's look.
    fn winamp_keys(&mut self, ctx: &egui::Context, view: &mut WinampView) -> bool {
        use egui::{Key, Modifiers};
        if ctx.wants_keyboard_input() {
            return false;
        }
        let pressed = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        let mut leave = false;
        for (key, button) in [(Key::Z, 0), (Key::X, 1), (Key::C, 2), (Key::V, 3), (Key::B, 4), (Key::L, 5)] {
            if pressed(Modifiers::NONE, key) {
                leave |= self.transport(view, button);
            }
        }
        if pressed(Modifiers::NONE, Key::R) {
            leave |= self.winamp_click(view, Hit::Repeat, ctx, None);
        }
        if pressed(Modifiers::NONE, Key::S) {
            leave |= self.winamp_click(view, Hit::Shuffle, ctx, None);
        }
        if pressed(Modifiers::COMMAND, Key::D) {
            leave |= self.winamp_click(view, Hit::Clutter(3), ctx, None);
        }
        if pressed(Modifiers::ALT, Key::G) {
            leave |= self.winamp_click(view, Hit::EqToggle, ctx, None);
        }
        if pressed(Modifiers::ALT, Key::E) {
            leave |= self.winamp_click(view, Hit::PlToggle, ctx, None);
        }
        if pressed(Modifiers::COMMAND, Key::W) {
            leave |= self.winamp_click(view, Hit::Shade, ctx, None);
        }
        if pressed(Modifiers::COMMAND, Key::A) {
            view.selected.fill(true);
        }
        if pressed(Modifiers::NONE, Key::Delete) {
            self.remove_rows(view, |_, selected| selected);
        }
        if pressed(Modifiers::NONE, Key::Enter) {
            if let Some(row) = view.anchor.filter(|r| *r < self.queue.len()) {
                self.queue_jump(row);
            }
        }
        leave
    }

    /// The marquee's text: a message while something is dragged, else the song.
    fn marquee(&self, view: &WinampView) -> String {
        if let Some((text, at)) = &view.message {
            if at.elapsed() < Duration::from_millis(900) {
                return text.clone();
            }
        }
        if let Some((text, at)) = &self.toast {
            if at.elapsed() < Duration::from_secs(4) {
                return text.clone();
            }
        }
        match &self.current {
            Some(t) => format!("{}. {} - {} ({})", self.queue_index + 1, t.artist_name(), t.title, format_duration(self.duration)),
            None => format!("oxytide {}", env!("CARGO_PKG_VERSION")),
        }
    }

    fn draw_main(&self, pen: &Pen, view: &WinampView, layout: Layout, focused: bool) {
        let active = focused && view.active == Part::Main;
        let held = |h: Hit| usize::from(view.held == Some(h));
        if layout.shade {
            pen.sprite(if active { s::SHADE_BACK_ACTIVE } else { s::SHADE_BACK }, 0.0, 0.0);
            pen.sprite(s::OPTIONS[held(Hit::Options)], 6.0, 3.0);
            pen.sprite(s::MINIMIZE[held(Hit::Minimize)], 244.0, 3.0);
            pen.sprite(s::UNSHADE[held(Hit::Shade)], 254.0, 3.0);
            pen.sprite(s::CLOSE[held(Hit::Close)], 264.0, 3.0);
            if self.duration > 0.0 && self.current.is_some() {
                let frac = view.seek_to.unwrap_or(self.position) / self.duration;
                pen.sprite(s::SHADE_POS_BACK, 226.0, 4.0);
                pen.sprite(s::SHADE_POS_THUMB, 226.0 + (frac.clamp(0.0, 1.0) as f32 * 14.0).round(), 4.0);
            }
            if let Some(text) = self.clock_text(view) {
                pen.text(127.0, 4.0, &text);
            }
            return;
        }
        pen.sprite(s::MAIN, 0.0, 0.0);
        pen.sprite(if active { s::TITLE_ACTIVE } else { s::TITLE }, 0.0, 0.0);
        pen.sprite(s::OPTIONS[held(Hit::Options)], 6.0, 3.0);
        pen.sprite(s::MINIMIZE[held(Hit::Minimize)], 244.0, 3.0);
        pen.sprite(s::SHADE[held(Hit::Shade)], 254.0, 3.0);
        pen.sprite(s::CLOSE[held(Hit::Close)], 264.0, 3.0);

        pen.sprite(s::CLUTTER, 10.0, 22.0);
        for (i, (sprite, top)) in s::CLUTTER_PRESSED.into_iter().enumerate() {
            let down = view.held == Some(Hit::Clutter(i as u8))
                || (i == 0 && view.options_at.is_some())
                || (i == 1 && self.cfg.winamp.on_top)
                || (i == 3 && self.cfg.winamp.double);
            if down {
                pen.sprite(sprite, 10.0, 22.0 + f32::from(top));
            }
        }

        // play state and the clock
        let stopped = view.stopped || self.finished || self.current.is_none();
        if stopped {
            pen.sprite(s::STOPPED, 26.0, 28.0);
        } else if self.playing {
            pen.sprite(s::PLAYING, 26.0, 28.0);
            pen.sprite(if self.loading.is_some() { s::NOT_WORKING } else { s::WORKING }, 24.0, 28.0);
        } else {
            pen.sprite(s::PAUSED, 26.0, 28.0);
        }
        // paused: the clock blinks
        let blink_off = !stopped && !self.playing && (view.marquee_since.elapsed().as_millis() / 500) % 2 == 1;
        if !stopped && !blink_off {
            let remaining = self.cfg.winamp.remaining;
            let secs = if remaining { self.duration - self.position } else { self.position };
            if remaining {
                if view.nums_ex {
                    pen.digit(11, 36.0, 26.0);
                } else {
                    pen.part(Sprite { sheet: Sheet::Numbers, x: 20, y: 6, w: 5, h: 1 }, 0, 0, 5, 1, 36.0, 32.0);
                }
            }
            let [a, b, c, d] = clock(secs);
            for (digit, x) in [(a, 48.0), (b, 60.0), (c, 78.0), (d, 90.0)] {
                pen.digit(digit, x, 26.0);
            }
        }

        self.draw_vis(pen, view);

        // song title and format
        let text = &view.marquee_text;
        let clip = pen.rect(111.0, 27.0, 154.0, 6.0);
        let marquee = Pen { painter: &pen.painter.with_clip_rect(clip), ..*pen };
        let chars: Vec<char> = text.chars().collect();
        if chars.len() * 5 <= 154 {
            marquee.text(111.0, 27.0, text);
        } else {
            let looped: Vec<char> = chars.iter().copied().chain("  ***  ".chars()).collect();
            let step = (view.marquee_since.elapsed().as_millis() / 150) as usize % looped.len();
            let shown: String = looped.iter().cycle().skip(step).take(32).collect();
            marquee.text(111.0, 27.0, &shown);
        }
        if stopped {
            pen.sprite(s::MONO[0], 212.0, 41.0);
            pen.sprite(s::STEREO[0], 239.0, 41.0);
        } else {
            let kbps = match self.now_quality.as_str() {
                "HIGH" => "320",
                "LOW" => "96",
                _ => "",
            };
            pen.text(111.0 + (3 - kbps.len()) as f32 * 5.0, 43.0, kbps);
            let (rate, channels) = self.now_format;
            if rate > 0 {
                let khz = (rate / 1000).to_string();
                pen.text(156.0 + (2_usize.saturating_sub(khz.len())) as f32 * 5.0, 43.0, &khz);
            }
            pen.sprite(s::MONO[usize::from(channels == 1)], 212.0, 41.0);
            pen.sprite(s::STEREO[usize::from(channels >= 2)], 239.0, 41.0);
        }

        let volume = self.cfg.volume.clamp(0.0, 1.0);
        pen.sprite(s::volume((volume * 27.0).round() as u16), 107.0, 57.0);
        pen.sprite(s::VOLUME_THUMB[held(Hit::Volume)], 107.0 + (volume * 54.0).round(), 58.0);
        let balance = self.cfg.winamp.balance.clamp(-1.0, 1.0);
        pen.sprite(s::balance((balance.abs() * 27.0).round() as u16), 177.0, 57.0);
        pen.sprite(s::BALANCE_THUMB[held(Hit::Balance)], 177.0 + (f32::midpoint(balance, 1.0) * 24.0).round(), 58.0);

        let toggle = |on: bool, h: Hit| usize::from(on) * 2 + held(h);
        pen.sprite(s::EQ_TOGGLE[toggle(self.cfg.winamp.equalizer, Hit::EqToggle)], 219.0, 58.0);
        pen.sprite(s::PL_TOGGLE[toggle(self.cfg.winamp.playlist, Hit::PlToggle)], 242.0, 58.0);

        pen.sprite(s::POS_BACK, 16.0, 72.0);
        if self.duration > 0.0 && !stopped {
            let frac = (view.seek_to.unwrap_or(self.position) / self.duration).clamp(0.0, 1.0) as f32;
            pen.sprite(s::POS_THUMB[held(Hit::Position)], 16.0 + (frac * 219.0).round(), 72.0);
        }

        for (i, x) in [16.0, 39.0, 62.0, 85.0, 108.0].into_iter().enumerate() {
            pen.sprite(s::TRANSPORT[i][held(Hit::Transport(i as u8))], x, 88.0);
        }
        pen.sprite(s::EJECT[held(Hit::Transport(5))], 136.0, 89.0);
        pen.sprite(s::SHUFFLE[toggle(self.shuffle_on(), Hit::Shuffle)], 164.0, 89.0);
        pen.sprite(s::REPEAT[toggle(self.repeat_mode() != RepeatMode::Off, Hit::Repeat)], 210.0, 89.0);
    }

    /// The clock in the skin font for the rolled-up window: "-3:21" or " 1:05".
    fn clock_text(&self, view: &WinampView) -> Option<String> {
        if view.stopped || self.finished || self.current.is_none() {
            return None;
        }
        let remaining = self.cfg.winamp.remaining;
        let secs = if remaining { self.duration - self.position } else { self.position };
        let [a, b, c, d] = clock(secs);
        Some(format!("{}{a}{b}:{c}{d}", if remaining { '-' } else { ' ' }))
    }

    fn draw_vis(&self, pen: &Pen, view: &WinampView) {
        let colours = &view.vis_colors;
        let (x0, y0) = (24.0, 43.0);
        match self.cfg.winamp.vis {
            VisMode::Off => {}
            VisMode::Spectrum => {
                pen.fill(x0, y0, 76.0, 16.0, colours[0]);
                for y in (1..16).step_by(2) {
                    for x in (1..76).step_by(2) {
                        pen.fill(x0 + x as f32, y0 + y as f32, 1.0, 1.0, colours[1]);
                    }
                }
                for (b, (bar, peak)) in view.bars.iter().zip(view.peaks).enumerate() {
                    let x = x0 + b as f32 * 4.0;
                    let height = bar.round() as usize;
                    for row in (16 - height)..16 {
                        pen.fill(x, y0 + row as f32, 3.0, 1.0, colours[2 + row]);
                    }
                    let peak = peak.round();
                    if peak >= 1.0 {
                        pen.fill(x, y0 + 16.0 - peak, 3.0, 1.0, colours[23]);
                    }
                }
            }
            VisMode::Oscilloscope => {
                pen.fill(x0, y0, 76.0, 16.0, colours[0]);
                for y in (1..16).step_by(2) {
                    for x in (1..76).step_by(2) {
                        pen.fill(x0 + x as f32, y0 + y as f32, 1.0, 1.0, colours[1]);
                    }
                }
                let wave = if self.playing { self.eq_shared.wave() } else { [0.0; crate::eq::WAVE_POINTS] };
                let mut last: Option<i32> = None;
                for (x, sample) in wave.iter().take(76).enumerate() {
                    let y = (8.0 - sample * 8.0).round().clamp(0.0, 15.0) as i32;
                    let (from, to) = last.map_or((y, y), |l| (l.min(y), l.max(y)));
                    for yy in from..=to {
                        let colour = colours[18 + ((yy - 8).unsigned_abs() as usize * 5 / 9).min(4)];
                        pen.fill(x0 + x as f32, y0 + yy as f32, 1.0, 1.0, colour);
                    }
                    last = Some(y);
                }
            }
        }
    }

    fn draw_equalizer(&self, pen: &Pen, view: &WinampView, top: f32, focused: bool) {
        let active = focused && view.active == Part::Eq;
        let held = |h: Hit| usize::from(view.held == Some(h));
        pen.sprite(s::EQ_BACK, 0.0, top);
        pen.sprite(if active { s::EQ_TITLE_ACTIVE } else { s::EQ_TITLE }, 0.0, top);
        pen.sprite(s::EQ_CLOSE[held(Hit::EqClose)], 264.0, top + 3.0);
        let eq = &self.cfg.eq;
        pen.sprite(s::EQ_ON[usize::from(eq.enabled) * 2 + held(Hit::EqOn)], 14.0, top + 18.0);
        pen.sprite(s::EQ_AUTO[usize::from(eq.auto_headroom) * 2 + held(Hit::EqAuto)], 40.0, top + 18.0);
        pen.sprite(s::EQ_PRESETS[held(Hit::EqPresets) | usize::from(view.presets_at.is_some())], 217.0, top + 18.0);

        // the graph: the preamp's line and a curve through the bands
        let (gx, gy) = (86.0, top + 17.0);
        pen.sprite(s::EQ_GRAPH, gx, gy);
        let row = |db: f32| ((9.0 - db / 12.0 * 9.0).round()).clamp(0.0, 18.0);
        pen.sprite(s::EQ_PREAMP_LINE, gx, gy + row(eq.preamp_db));
        let gains: Vec<f32> = eq.bands.iter().map(|b| b.gain_db.clamp(-12.0, 12.0)).collect();
        let mut last: Option<f32> = None;
        for x in 0..113 {
            let t = x as f32 / 112.0 * 9.0;
            let i = (t.floor() as usize).min(8);
            let f = t - i as f32;
            // Catmull-Rom through the ten points
            let p = |k: isize| gains[(i as isize + k).clamp(0, 9) as usize];
            let (p0, p1, p2, p3) = (p(-1), p(0), p(1), p(2));
            let v = 0.5 * (2.0 * p1 + (-p0 + p2) * f + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * f * f + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * f * f * f);
            let y = row(v);
            let (from, to) = last.map_or((y, y), |l| (l.min(y), l.max(y)));
            let mut yy = from;
            while yy <= to {
                pen.fill(gx + x as f32, gy + yy, 1.0, 1.0, view.graph_colors[(yy as usize).min(18)]);
                yy += 1.0;
            }
            last = Some(y);
        }

        let slider = |i: u8, value: f32, x: f32| {
            let v = f32::midpoint(value / 12.0, 1.0).clamp(0.0, 1.0);
            pen.sprite(s::eq_slider((v * 27.0).round() as u16), x, top + 38.0);
            pen.sprite(s::EQ_THUMB[held(Hit::EqSlider(i))], x + 1.0, top + 38.0 + ((1.0 - v) * 52.0).round());
        };
        slider(0, eq.preamp_db, 21.0);
        for (i, band) in eq.bands.iter().enumerate() {
            slider(i as u8 + 1, band.gain_db, 78.0 + 18.0 * i as f32);
        }
    }

    fn draw_playlist(&self, pen: &Pen, view: &WinampView, top: f32, focused: bool, over: Option<Hit>) {
        let a = usize::from(focused && view.active == Part::Pl);
        // frame: corners, title, tiles
        pen.sprite(s::PL_TOP_LEFT[a], 0.0, top);
        let mut x = 25.0;
        while x < 250.0 {
            pen.sprite(s::PL_TOP_TILE[a], x, top);
            x += 25.0;
        }
        pen.sprite(s::PL_TITLE[a], 87.0, top);
        pen.sprite(s::PL_TOP_RIGHT[a], 250.0, top);
        let mut y = LIST_TOP;
        while y < PL_H - 38.0 {
            let h = (PL_H - 38.0 - y).min(29.0) as u16;
            pen.part(s::PL_LEFT_TILE, 0, 0, 12, h, 0.0, top + y);
            pen.part(s::PL_RIGHT_TILE, 0, 0, 20, h, 255.0, top + y);
            y += 29.0;
        }
        pen.sprite(s::PL_BOTTOM_LEFT, 0.0, top + PL_H - 38.0);
        pen.sprite(s::PL_BOTTOM_RIGHT, 125.0, top + PL_H - 38.0);
        if view.held == Some(Hit::PlClose) {
            pen.sprite(s::PL_CLOSE_PRESSED, 264.0, top + 3.0);
        }

        // the songs
        let colours = view.list;
        pen.fill(12.0, top + LIST_TOP, 243.0, LIST_H, colours.normal_bg);
        let list_clip = pen.rect(12.0, top + LIST_TOP, 243.0, LIST_H);
        let painter = pen.painter.with_clip_rect(list_clip);
        let font = egui::FontId::proportional(9.0 * pen.px);
        let digits = self.queue.len().to_string().len();
        for (r, i) in (view.scroll..self.queue.len()).take(VISIBLE_ROWS).enumerate() {
            let Some(track) = self.queue.get(i) else { break };
            let y = top + LIST_TOP + r as f32 * ROW_H;
            if view.selected.get(i).copied().unwrap_or(false) {
                pen.fill(12.0, y, 243.0, ROW_H, colours.selected_bg);
            }
            let colour = if i == self.queue_index { colours.current } else { colours.normal };
            let length = format_duration(f64::from(track.duration));
            let length_w = painter.layout_no_wrap(length.clone(), font.clone(), colour).size().x;
            let right = pen.at(253.0, y + ROW_H / 2.0);
            painter.text(right, egui::Align2::RIGHT_CENTER, &length, font.clone(), colour);
            let name = format!("{:>digits$}. {} - {}", i + 1, track.artist_name(), track.title);
            let name_clip = Rect::from_min_max(pen.at(12.0, y), pos2(right.x - length_w - 4.0 * pen.px, pen.at(0.0, y + ROW_H).y));
            painter.with_clip_rect(name_clip.intersect(list_clip)).text(pen.at(14.0, y + ROW_H / 2.0), egui::Align2::LEFT_CENTER, name, font.clone(), colour);
        }

        // scroll bar
        let max = self.queue.len().saturating_sub(VISIBLE_ROWS);
        let frac = if max == 0 { 0.0 } else { view.scroll as f32 / max as f32 };
        pen.sprite(s::PL_SCROLL[usize::from(view.held == Some(Hit::PlScroll))], 260.0, top + LIST_TOP + (frac * (LIST_H - 18.0)).round());

        // lengths: of the selected songs / of all, and the clock
        let total: u64 = self.queue.iter().map(|t| u64::from(t.duration)).sum();
        let chosen: u64 = self.queue.iter().zip(&view.selected).filter(|(_, s)| **s).map(|(t, _)| u64::from(t.duration)).sum();
        let lengths = format!("{}/{}", long_duration(chosen), long_duration(total));
        let bottom = top + PL_H - 38.0;
        let clip = pen.rect(125.0 + 7.0, bottom + 10.0, 66.0, 6.0);
        Pen { painter: &pen.painter.with_clip_rect(clip), ..*pen }.text(125.0 + 7.0, bottom + 10.0, &lengths);
        if let Some(text) = self.clock_text(view) {
            pen.text(125.0 + 66.0, bottom + 23.0, text.trim_start());
        }

        // an open menu: its bar and entries, the pointed one lit
        if let Some(menu) = view.menu {
            let (bar, entries) = menu.sprites();
            let (mx, mtop, _) = menu.area();
            pen.sprite(bar, mx - 3.0, top + mtop);
            for (i, entry) in entries.iter().enumerate() {
                let lit = over == Some(Hit::PlEntry(menu, i as u8));
                pen.sprite(entry[usize::from(lit)], mx, top + mtop + i as f32 * 18.0);
            }
        }
    }

    /// The options menu (right click, the O button) and the equalizer presets. True: back to
    /// Oxytide's look.
    fn winamp_menus(&mut self, ctx: &egui::Context, view: &mut WinampView) -> bool {
        let mut leave = false;
        let mut bottom = ctx.screen_rect().top();
        if let Some(at) = view.options_at {
            let mut close = false;
            let area = egui::Area::new(egui::Id::new("winamp_options")).order(egui::Order::Foreground).fixed_pos(at).constrain(true).show(ctx, |ui| {
                egui::Frame::menu(ui.style()).show(ui, |ui| ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                    menu_look(ui, 180.0);
                    if ui.button("Oxytide view").clicked() {
                        leave = true;
                        close = true;
                    }
                    ui.separator();
                    let mut flag = |ui: &mut egui::Ui, value: &mut bool, label: &str| {
                        if ui.checkbox(value, label).changed() {
                            close = true;
                            true
                        } else {
                            false
                        }
                    };
                    let mut w = self.cfg.winamp.clone();
                    let changed = flag(ui, &mut w.double, "Double size  (Ctrl+D)")
                        | flag(ui, &mut w.equalizer, "Equalizer  (Alt+G)")
                        | flag(ui, &mut w.playlist, "Playlist editor  (Alt+E)")
                        | flag(ui, &mut w.shade, "Windowshade  (Ctrl+W)")
                        | flag(ui, &mut w.on_top, "Always on top")
                        | flag(ui, &mut w.remaining, "Time remaining");
                    ui.menu_button("Visualization", |ui| {
                        for (mode, label) in [(VisMode::Spectrum, "Spectrum analyzer"), (VisMode::Oscilloscope, "Oscilloscope"), (VisMode::Off, "Off")] {
                            if ui.radio(w.vis == mode, label).clicked() {
                                w.vis = mode;
                                close = true;
                            }
                        }
                    });
                    ui.menu_button("Skins", |ui| {
                        let current = self.cfg.winamp.skin.clone();
                        if ui.radio(current.is_empty(), "Oxytide (built in)").clicked() {
                            self.switch_skin(ctx, view, String::new());
                            close = true;
                        }
                        for name in winamp::installed() {
                            let label = Path::new(&name).file_stem().map_or_else(|| name.clone(), |s| s.to_string_lossy().into_owned());
                            if ui.radio(current == name, label).clicked() {
                                self.switch_skin(ctx, view, name);
                                close = true;
                            }
                        }
                        ui.separator();
                        if ui.button("Load skin …").clicked() {
                            self.pick_skin(ctx);
                            close = true;
                        }
                        if ui.button("Open skins folder").clicked() {
                            let dir = winamp::skins_dir();
                            let _ = std::fs::create_dir_all(&dir);
                            open_url(&dir.display().to_string());
                            close = true;
                        }
                        if ui.button("Find skins online").clicked() {
                            open_url("https://skins.webamp.org/");
                            close = true;
                        }
                        ui.label(egui::RichText::new("Or drop a .wsz file on the window.").small().weak());
                    });
                    if changed || w != self.cfg.winamp {
                        if w.on_top != self.cfg.winamp.on_top {
                            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(window_level(w.on_top)));
                        }
                        self.cfg.winamp = w;
                        self.touch();
                    }
                    ui.separator();
                    if ui.button("Exit").clicked() {
                        self.quit();
                        close = true;
                    }
                }));
            });
            bottom = bottom.max(area.response.rect.bottom());
            if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                view.options_at = None;
            }
        }
        if let Some(at) = view.presets_at {
            let mut close = false;
            let area = egui::Area::new(egui::Id::new("winamp_presets")).order(egui::Order::Foreground).fixed_pos(at).constrain(true).show(ctx, |ui| {
                egui::Frame::menu(ui.style()).show(ui, |ui| ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                    menu_look(ui, 160.0);
                    let current = self.cfg.eq.preset_name().map(str::to_string);
                    let mut chosen: Option<crate::eq::EqSettings> = None;
                    for preset in crate::eq::presets() {
                        if ui.radio(current.as_deref() == Some(preset.name), preset.name).clicked() {
                            let mut eq = self.cfg.eq.clone();
                            eq.apply_gains(&preset.gains);
                            chosen = Some(eq);
                        }
                    }
                    if !self.cfg.eq.user_presets.is_empty() {
                        ui.separator();
                        for preset in &self.cfg.eq.user_presets {
                            if ui.radio(current.as_deref() == Some(preset.name.as_str()), &preset.name).clicked() {
                                let mut eq = self.cfg.eq.clone();
                                eq.bands = preset.bands;
                                eq.preamp_db = preset.preamp_db;
                                chosen = Some(eq);
                            }
                        }
                    }
                    if let Some(eq) = chosen {
                        self.cfg.eq = eq.clamped();
                        self.eq_shared.update(&self.cfg.eq);
                        self.touch();
                        close = true;
                    }
                }));
            });
            bottom = bottom.max(area.response.rect.bottom());
            if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                view.presets_at = None;
            }
        }
        view.menu_bottom = if view.options_at.is_some() || view.presets_at.is_some() { bottom - ctx.screen_rect().top() } else { 0.0 };
        leave
    }

    fn switch_skin(&mut self, ctx: &egui::Context, view: &mut WinampView, name: String) {
        match load_skin(&name) {
            Ok(skin) => {
                view.set_skin(ctx, skin);
                self.cfg.winamp.skin = name;
                self.touch();
            }
            Err(e) => self.toast(format!("The skin could not be opened: {}", crate::http::describe(&e))),
        }
    }

    /// Ask for a skin file (the dialog runs on a thread of its own).
    fn pick_skin(&mut self, ctx: &egui::Context) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.winamp_pick = Some(rx);
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new().name("oxytide-pick".into()).spawn(move || {
            // the Linux portal dialog needs a Tokio runtime
            let picked = tokio::runtime::Builder::new_current_thread().enable_all().build().ok().and_then(|rt| {
                rt.block_on(rfd::AsyncFileDialog::new().add_filter("Winamp skins", &["wsz", "zip"]).set_title("Choose a Winamp skin").pick_file())
            });
            if let Some(file) = picked {
                let _ = tx.send(file.path().to_path_buf());
            }
            ctx.request_repaint();
        });
        if spawned.is_err() {
            self.winamp_pick = None;
        }
    }

    fn take_picked_skin(&mut self, ctx: &egui::Context, view: &mut WinampView) {
        let Some(path) = self.winamp_pick.as_ref().and_then(|rx| rx.try_recv().ok()) else { return };
        self.winamp_pick = None;
        self.install_skin(ctx, view, &path);
    }

    /// Skin files dropped on the window.
    fn dropped_skins(&mut self, ctx: &egui::Context, view: &mut WinampView) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        for path in dropped {
            let skin = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("wsz") || e.eq_ignore_ascii_case("zip"));
            if skin {
                self.install_skin(ctx, view, &path);
            }
        }
    }

    fn install_skin(&mut self, ctx: &egui::Context, view: &mut WinampView, path: &Path) {
        match winamp::install(path) {
            Ok(name) => self.switch_skin(ctx, view, name),
            Err(e) => self.toast(format!("That is no Winamp skin: {}", crate::http::describe(&e))),
        }
    }
}

/// A skin by its file name in the skins folder (empty: Oxytide's own).
fn load_skin(name: &str) -> anyhow::Result<Skin> {
    if name.is_empty() {
        return Ok(Skin::builtin());
    }
    // only a plain file name: nothing outside the folder
    if Path::new(name).file_name().and_then(|n| n.to_str()) != Some(name) {
        anyhow::bail!("not a skin name");
    }
    Skin::open(&winamp::skins_dir().join(name))
}

/// A window size asked for: the size, when, how often.
pub(super) type SizeAsked = (Vec2, Instant, u8);

/// How often a size is asked for before the desktop gets its way.
const TRIES: u8 = 10;

/// Whether to ask for `size` (again). `KWin` answers the frame of a window coming or going with
/// the window's old outer size, after a size asked for in the same moment; some tiling desktops
/// never give a size asked for at all.
fn ask_size(ctx: &egui::Context, size: Vec2, asked: &mut Option<SizeAsked>) -> bool {
    let wrong = (ctx.screen_rect().size() - size).abs().max_elem() > 0.5;
    let due = match *asked {
        Some((s, at, tries)) if s == size => wrong && tries < TRIES && at.elapsed() > Duration::from_millis(300),
        _ => true,
    };
    if due {
        let tries = asked.filter(|(s, ..)| *s == size).map_or(1, |(_, _, n)| n + 1);
        *asked = Some((size, Instant::now(), tries));
    }
    due
}

/// A plain menu: entries without frames, the full width, close together.
fn menu_look(ui: &mut egui::Ui, width: f32) {
    ui.set_min_width(width);
    ui.visuals_mut().button_frame = false;
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.spacing_mut().button_padding = vec2(8.0, 4.0);
    ui.style_mut().override_text_style = Some(egui::TextStyle::Body);
}

fn window_level(on_top: bool) -> egui::WindowLevel {
    if on_top { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal }
}

/// "60" or "1k" for a band's frequency.
fn eq_label(freq: f32) -> String {
    if freq >= 1000.0 {
        let k = freq / 1000.0;
        if (k - k.round()).abs() < 0.05 { format!("{}k", k.round()) } else { format!("{k:.1}k") }
    } else {
        format!("{}", freq.round())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_are_where_winamp_has_them() {
        let view_layout = Layout { shade: false, eq: Some(116.0), pl: Some(232.0), height: 464.0 };
        assert_eq!(hit_main(20.0, 95.0), Hit::Transport(0));
        assert_eq!(hit_main(140.0, 95.0), Hit::Transport(5));
        assert_eq!(hit_main(266.0, 5.0), Hit::Close);
        assert_eq!(hit_main(100.0, 5.0), Hit::Title(Part::Main));
        assert_eq!(hit_main(120.0, 60.0), Hit::Volume);
        assert_eq!(hit_main(12.0, 50.0), Hit::Clutter(3));
        assert_eq!(hit_shaded(180.0, 6.0), Hit::Transport(1));
        assert_eq!(hit_equalizer(25.0, 60.0), Hit::EqSlider(0));
        assert_eq!(hit_equalizer(245.0, 60.0), Hit::EqSlider(10));
        assert_eq!(part_of(Hit::Body, view_layout, 300.0), Part::Pl);
        assert_eq!(part_of(Hit::Body, view_layout, 200.0), Part::Eq);
    }

    #[test]
    fn the_clock_and_lengths_read_like_winamps() {
        assert_eq!(clock(65.0), [0, 1, 0, 5]);
        assert_eq!(clock(6000.0), [9, 9, 0, 0]);
        assert_eq!(clock(-3.0), [0, 0, 0, 0]);
        assert_eq!(long_duration(3723), "1:02:03");
        assert_eq!(long_duration(83), "1:23");
        assert_eq!(eq_label(62.0), "62");
        assert_eq!(eq_label(1000.0), "1k");
        assert_eq!(eq_label(16000.0), "16k");
    }

    #[test]
    fn loud_bins_raise_the_bars_and_silence_leaves_them_down() {
        let mut bins = [-100.0_f32; 120];
        assert!(spectrum_bars(&bins).iter().all(|b| *b == 0.0));
        bins[0] = 0.0;
        bins[119] = -6.0;
        let bars = spectrum_bars(&bins);
        assert!(bars[0] > 15.0 && bars[18] > 13.0 && bars[9] == 0.0);
    }

    #[test]
    fn skin_names_cannot_leave_the_folder() {
        assert!(load_skin("../settings.json").is_err());
        assert!(load_skin("/etc/passwd").is_err());
        assert!(load_skin("").is_ok());
    }
}

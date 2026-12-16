//! Oxytide's own skin, drawn in code into bitmaps of the classic layout: dark slate panels, a
//! mint display. Every other skin falls back to these bitmaps for what it leaves out.

use eframe::egui::{Color32, ColorImage};

use super::{ListColors, Sheet};

const BODY_TOP: Color32 = Color32::from_rgb(46, 52, 70);
const BODY_BOTTOM: Color32 = Color32::from_rgb(29, 33, 46);
const LIGHT: Color32 = Color32::from_rgb(86, 95, 124);
const DARK: Color32 = Color32::from_rgb(13, 15, 22);
const BUTTON: Color32 = Color32::from_rgb(58, 65, 87);
const BUTTON_DOWN: Color32 = Color32::from_rgb(36, 41, 56);
const LCD: Color32 = Color32::from_rgb(7, 11, 15);
const LCD_DIM: Color32 = Color32::from_rgb(20, 40, 36);
const MINT: Color32 = Color32::from_rgb(110, 231, 183);
const MINT_SOFT: Color32 = Color32::from_rgb(64, 150, 120);
const LABEL: Color32 = Color32::from_rgb(150, 160, 186);
const ICON: Color32 = Color32::from_rgb(206, 214, 232);
const TITLE_TOP: Color32 = Color32::from_rgb(70, 80, 108);
const TITLE_BOTTOM: Color32 = Color32::from_rgb(40, 46, 63);
const TITLE_DIM_TOP: Color32 = Color32::from_rgb(52, 58, 76);
const TITLE_DIM_BOTTOM: Color32 = Color32::from_rgb(36, 41, 55);
const RED: Color32 = Color32::from_rgb(230, 80, 80);

/// The visualisation's colours: background, dots, 16 bars from the top, 5 oscilloscope
/// colours, peaks.
pub const VIS: [Color32; 24] = [
    LCD,
    Color32::from_rgb(22, 30, 34),
    Color32::from_rgb(244, 114, 182),
    Color32::from_rgb(240, 120, 170),
    Color32::from_rgb(232, 128, 160),
    Color32::from_rgb(220, 138, 150),
    Color32::from_rgb(204, 150, 140),
    Color32::from_rgb(186, 162, 138),
    Color32::from_rgb(166, 176, 140),
    Color32::from_rgb(146, 190, 146),
    Color32::from_rgb(128, 204, 156),
    Color32::from_rgb(116, 214, 166),
    Color32::from_rgb(110, 222, 176),
    Color32::from_rgb(104, 210, 172),
    Color32::from_rgb(96, 196, 166),
    Color32::from_rgb(88, 180, 156),
    Color32::from_rgb(80, 164, 146),
    Color32::from_rgb(72, 148, 134),
    Color32::from_rgb(200, 255, 230),
    Color32::from_rgb(150, 240, 200),
    MINT,
    Color32::from_rgb(80, 190, 150),
    Color32::from_rgb(50, 140, 110),
    Color32::from_rgb(236, 240, 250),
];

pub const LIST: ListColors = ListColors {
    normal: MINT,
    current: Color32::from_rgb(240, 244, 255),
    normal_bg: LCD,
    selected_bg: Color32::from_rgb(38, 70, 96),
};

/// A bitmap being drawn.
struct Canvas {
    w: usize,
    h: usize,
    px: Vec<Color32>,
}

impl Canvas {
    fn new(sheet: Sheet, fill: Color32) -> Self {
        let [w, h] = sheet.size();
        Self { w, h, px: vec![fill; w * h] }
    }

    fn set(&mut self, x: i32, y: i32, c: Color32) {
        if x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h {
            self.px[y as usize * self.w + x as usize] = c;
        }
    }

    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color32) {
        for yy in y..y + h {
            for xx in x..x + w {
                self.set(xx, yy, c);
            }
        }
    }

    fn vgradient(&mut self, x: i32, y: i32, w: i32, h: i32, top: Color32, bottom: Color32) {
        for i in 0..h {
            let t = if h > 1 { i as f32 / (h - 1) as f32 } else { 0.0 };
            self.rect(x, y + i, w, 1, mix(top, bottom, t));
        }
    }

    /// A raised edge: light top and left, dark bottom and right.
    fn raised(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.rect(x, y, w, 1, LIGHT);
        self.rect(x, y, 1, h, LIGHT);
        self.rect(x, y + h - 1, w, 1, DARK);
        self.rect(x + w - 1, y, 1, h, DARK);
    }

    /// A sunken edge.
    fn sunken(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.rect(x, y, w, 1, DARK);
        self.rect(x, y, 1, h, DARK);
        self.rect(x, y + h - 1, w, 1, LIGHT);
        self.rect(x + w - 1, y, 1, h, LIGHT);
    }

    /// A display: dark glass in a sunken frame.
    fn lcd(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.rect(x, y, w, h, LCD);
        self.sunken(x, y, w, h);
    }

    /// A button: raised (`down`: pressed in) with its face.
    fn button(&mut self, x: i32, y: i32, w: i32, h: i32, down: bool) {
        if down {
            self.rect(x, y, w, h, BUTTON_DOWN);
            self.sunken(x, y, w, h);
        } else {
            self.vgradient(x, y, w, h, mix(BUTTON, LIGHT, 0.25), BUTTON);
            self.raised(x, y, w, h);
        }
    }

    /// A picture given as rows of `#` (set) and anything else (left alone).
    fn bits(&mut self, x: i32, y: i32, rows: &[&str], c: Color32) {
        for (dy, row) in rows.iter().enumerate() {
            for (dx, ch) in row.chars().enumerate() {
                if ch == '#' {
                    self.set(x + dx as i32, y + dy as i32, c);
                }
            }
        }
    }

    /// Text in the skin font, 5 pixels a character.
    fn text(&mut self, x: i32, y: i32, text: &str, c: Color32) {
        for (i, ch) in text.chars().enumerate() {
            if let Some(rows) = font(ch) {
                self.bits(x + i as i32 * 5, y, &rows, c);
            }
        }
    }

    /// Text centred in a box of width `w`.
    fn text_centred(&mut self, x: i32, y: i32, w: i32, text: &str, c: Color32) {
        let width = text.chars().count() as i32 * 5 - 1;
        self.text(x + (w - width) / 2, y, text, c);
    }

    fn into_image(self) -> ColorImage {
        ColorImage { size: [self.w, self.h], pixels: self.px }
    }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(ch(a.r(), b.r()), ch(a.g(), b.g()), ch(a.b(), b.b()))
}

/// The skin font: up to 4 × 5 pixels a character.
fn font(c: char) -> Option<[&'static str; 5]> {
    let rows = match c.to_ascii_lowercase() {
        'a' => [".##.", "#..#", "####", "#..#", "#..#"],
        'b' => ["###.", "#..#", "###.", "#..#", "###."],
        'c' => [".###", "#...", "#...", "#...", ".###"],
        'd' => ["###.", "#..#", "#..#", "#..#", "###."],
        'e' => ["####", "#...", "###.", "#...", "####"],
        'f' => ["####", "#...", "###.", "#...", "#..."],
        'g' => [".###", "#...", "#.##", "#..#", ".###"],
        'h' => ["#..#", "#..#", "####", "#..#", "#..#"],
        'i' => ["###", ".#.", ".#.", ".#.", "###"],
        'j' => ["..##", "...#", "...#", "#..#", ".##."],
        'k' => ["#..#", "#.#.", "##..", "#.#.", "#..#"],
        'l' => ["#...", "#...", "#...", "#...", "####"],
        'm' => ["#..#", "####", "####", "#..#", "#..#"],
        'n' => ["#..#", "##.#", "#.##", "#..#", "#..#"],
        'o' => [".##.", "#..#", "#..#", "#..#", ".##."],
        'p' => ["###.", "#..#", "###.", "#...", "#..."],
        'q' => [".##.", "#..#", "#..#", "#.#.", ".#.#"],
        'r' => ["###.", "#..#", "###.", "#.#.", "#..#"],
        's' => [".###", "#...", ".##.", "...#", "###."],
        't' => ["###", ".#.", ".#.", ".#.", ".#."],
        'u' => ["#..#", "#..#", "#..#", "#..#", ".##."],
        'v' => ["#.#", "#.#", "#.#", "#.#", ".#."],
        'w' => ["#..#", "#..#", "####", "####", "#..#"],
        'x' => ["#..#", "#..#", ".##.", "#..#", "#..#"],
        'y' => ["#.#", "#.#", ".#.", ".#.", ".#."],
        'z' => ["####", "...#", ".##.", "#...", "####"],
        '0' => ["###", "#.#", "#.#", "#.#", "###"],
        '1' => [".#.", "##.", ".#.", ".#.", "###"],
        '2' => ["###", "..#", "###", "#..", "###"],
        '3' => ["###", "..#", ".##", "..#", "###"],
        '4' => ["#.#", "#.#", "###", "..#", "..#"],
        '5' => ["###", "#..", "###", "..#", "###"],
        '6' => ["###", "#..", "###", "#.#", "###"],
        '7' => ["###", "..#", "..#", ".#.", ".#."],
        '8' => ["###", "#.#", "###", "#.#", "###"],
        '9' => ["###", "#.#", "###", "..#", "###"],
        '"' => ["#.#", "#.#", "...", "...", "..."],
        '@' => [".##.", "#..#", "#.##", "#...", ".###"],
        '…' => ["....", "....", "....", "....", "#.#."],
        '.' => [".", ".", ".", ".", "#"],
        ':' => [".", "#", ".", "#", "."],
        '(' => [".#", "#.", "#.", "#.", ".#"],
        ')' => ["#.", ".#", ".#", ".#", "#."],
        '-' => ["...", "...", "###", "...", "..."],
        '\'' => ["#", "#", ".", ".", "."],
        '!' => ["#", "#", "#", ".", "#"],
        '_' => ["....", "....", "....", "....", "####"],
        '+' => ["...", ".#.", "###", ".#.", "..."],
        '\\' => ["#..", "#..", ".#.", "..#", "..#"],
        '/' => ["..#", "..#", ".#.", "#..", "#.."],
        '[' => ["##", "#.", "#.", "#.", "##"],
        ']' => ["##", ".#", ".#", ".#", "##"],
        '^' => [".#.", "#.#", "...", "...", "..."],
        '&' => [".#..", "#.#.", ".#..", "#.#.", ".#.#"],
        '%' => ["#..#", "..#.", ".#..", "#...", "#..#"],
        ',' => [".", ".", ".", "#", "#"],
        '=' => ["...", "###", "...", "###", "..."],
        '$' => [".###", "##..", ".##.", "..##", "###."],
        '#' => [".#.#", "####", ".#.#", "####", ".#.#"],
        'å' => [".##.", ".##.", "#..#", "####", "#..#"],
        'ö' => ["#..#", ".##.", "#..#", "#..#", ".##."],
        'ä' => ["#..#", ".##.", "#..#", "####", "#..#"],
        '?' => ["###.", "...#", ".##.", "....", ".#.."],
        '*' => ["#.#", ".#.", "#.#", "...", "..."],
        _ => return None,
    };
    Some(rows)
}

/// The characters of `text.bmp`, row by row as the skin font has them.
const TEXT_ROWS: [&str; 3] = ["abcdefghijklmnopqrstuvwxyz\"@   ", "0123456789….:()-'!_+\\/[]^&%,=$#", "åöä?*"];

/// One of Oxytide's bitmaps.
pub fn sheet(sheet: Sheet) -> ColorImage {
    match sheet {
        Sheet::Main => main(),
        Sheet::Titlebar => titlebar(),
        Sheet::Cbuttons => cbuttons(),
        Sheet::Shufrep => shufrep(),
        Sheet::Posbar => posbar(),
        Sheet::Volume => slider_sheet(false),
        Sheet::Balance => slider_sheet(true),
        Sheet::Monoster => monoster(),
        Sheet::Playpaus => playpaus(),
        Sheet::Numbers => numbers(),
        Sheet::Text => text(),
        Sheet::Eqmain => eqmain(),
        Sheet::Pledit => pledit(),
    }
}

fn body(c: &mut Canvas, x: i32, y: i32, w: i32, h: i32) {
    c.vgradient(x, y, w, h, BODY_TOP, BODY_BOTTOM);
    c.raised(x, y, w, h);
}

fn main() -> ColorImage {
    let mut c = Canvas::new(Sheet::Main, BODY_BOTTOM);
    body(&mut c, 0, 0, 275, 116);
    // left display: clutter bar, state, time (with its colon), visualisation
    c.lcd(8, 20, 96, 45);
    c.rect(72, 30, 2, 2, MINT);
    c.rect(72, 35, 2, 2, MINT);
    // song title, bit rate, sample rate
    c.lcd(108, 23, 160, 14);
    c.lcd(109, 40, 19, 11);
    c.text(131, 43, "kbps", LABEL);
    c.lcd(154, 40, 14, 11);
    c.text(171, 43, "khz", LABEL);
    // volume and balance sit in grooves
    c.sunken(106, 56, 70, 15);
    c.sunken(176, 56, 40, 15);
    // position
    c.sunken(15, 71, 250, 12);
    // the corner mark
    c.bits(253, 91, &[".####.", "#....#", "#.##.#", "#.##.#", "#....#", ".####."], MINT_SOFT);
    c.into_image()
}

fn titlebar() -> ColorImage {
    let mut c = Canvas::new(Sheet::Titlebar, BODY_BOTTOM);
    for (y, active) in [(0, true), (15, false), (57, true), (72, false)] {
        title_strip(&mut c, 27, y, active, "oxytide");
    }
    for (y, active) in [(29, true), (42, false)] {
        shade_strip(&mut c, 27, y, active);
    }
    // options, minimise, close, shade, unshade: normal above, pressed below
    let small = |c: &mut Canvas, x: i32, y: i32, down: bool, icon: &[&str]| {
        c.button(x, y, 9, 9, down);
        c.bits(x + 2 + i32::from(down), y + 2 + i32::from(down), icon, ICON);
    };
    let options: &[&str] = &["#####", ".....", "#####", ".....", "#####"];
    let minimise: &[&str] = &[".....", ".....", ".....", ".....", "#####"];
    let close: &[&str] = &["#...#", ".#.#.", "..#..", ".#.#.", "#...#"];
    let shade: &[&str] = &["#####", "#####", ".....", ".....", "....."];
    let unshade: &[&str] = &["#####", "#...#", "#...#", "#...#", "#####"];
    for (down, y) in [(false, 0), (true, 9)] {
        small(&mut c, 0, y, down, options);
        small(&mut c, 9, y, down, minimise);
        small(&mut c, 18, y, down, close);
    }
    for (down, x) in [(false, 0), (true, 9)] {
        small(&mut c, x, 18, down, shade);
        small(&mut c, x, 27, down, unshade);
    }
    // the shade mode's position bar
    c.lcd(0, 36, 17, 7);
    for x in [17, 20, 23] {
        c.rect(x, 36, 3, 7, MINT);
    }
    // clutter bar: O A I D V, then disabled, then the pressed letters
    for (x, colour) in [(304, LABEL), (312, mix(LABEL, LCD, 0.6))] {
        c.rect(x, 0, 8, 43, LCD);
        for (letter, top) in [('o', 3), ('a', 11), ('i', 18), ('d', 25), ('v', 33)] {
            if let Some(rows) = font(letter) {
                c.bits(x + 2, top + 1, &rows, colour);
            }
        }
    }
    for (letter, (x, y, h)) in ['o', 'a', 'i', 'd', 'v'].iter().zip([(304, 47, 8), (312, 55, 7), (320, 62, 7), (328, 69, 8), (336, 77, 7)]) {
        c.rect(x, y, 8, h, BUTTON_DOWN);
        if let Some(rows) = font(*letter) {
            c.bits(x + 2, y + 1, &rows, MINT);
        }
    }
    c.into_image()
}

fn title_strip(c: &mut Canvas, x: i32, y: i32, active: bool, title: &str) {
    let (top, bottom) = if active { (TITLE_TOP, TITLE_BOTTOM) } else { (TITLE_DIM_TOP, TITLE_DIM_BOTTOM) };
    c.vgradient(x, y, 275, 14, top, bottom);
    c.rect(x, y, 275, 1, if active { LIGHT } else { BUTTON });
    // grip lines either side of the name
    let ridge = if active { mix(LIGHT, MINT, 0.25) } else { BUTTON };
    let name_w = title.chars().count() as i32 * 5 + 10;
    let name_x = x + (275 - name_w) / 2;
    for yy in [y + 4, y + 7, y + 10] {
        c.rect(x + 22, yy, name_x - x - 26, 1, ridge);
        c.rect(name_x + name_w + 4, yy, x + 236 - (name_x + name_w + 4), 1, ridge);
    }
    c.text_centred(x, y + 4, 275, title, if active { ICON } else { LABEL });
}

fn shade_strip(c: &mut Canvas, x: i32, y: i32, active: bool) {
    let (top, bottom) = if active { (TITLE_TOP, TITLE_BOTTOM) } else { (TITLE_DIM_TOP, TITLE_DIM_BOTTOM) };
    c.vgradient(x, y, 275, 14, top, bottom);
    c.rect(x, y, 275, 1, if active { LIGHT } else { BUTTON });
    // time display
    c.lcd(x + 125, y + 2, 32, 10);
    // the small transport buttons: previous, play, pause, stop, next, eject
    let icons: [(i32, &[&str]); 6] = [
        (169, &["#..#", "#.##", "####", "#.##", "#..#"]),
        (177, &["#...", "##..", "###.", "##..", "#..."]),
        (185, &["##.##", "##.##", "##.##", "##.##", "##.##"]),
        (194, &["####", "####", "####", "####", "...."]),
        (203, &["#..#", "##.#", "####", "##.#", "#..#"]),
        (211, &["..#..", ".###.", "#####", ".....", "#####"]),
    ];
    for (ix, rows) in icons {
        c.bits(x + ix - 27 + 1, y + 4, rows, if active { ICON } else { LABEL });
    }
}

fn cbuttons() -> ColorImage {
    let mut c = Canvas::new(Sheet::Cbuttons, BODY_BOTTOM);
    let icons: [(i32, i32, &[&str]); 5] = [
        (0, 23, &["##...#..#", "##..##.##", "##.######", "##..##.##", "##...#..#"]),
        (23, 23, &["##...", "####.", "#####", "####.", "##..."]),
        (46, 23, &["##.##", "##.##", "##.##", "##.##", "##.##"]),
        (69, 23, &["#####", "#####", "#####", "#####", "#####"]),
        (92, 22, &["#..#...##", "##.##..##", "######.##", "##.##..##", "#..#...##"]),
    ];
    for (x, w, icon) in icons {
        for (y, down) in [(0, false), (18, true)] {
            c.button(x, y, w, 18, down);
            let iw = icon[0].len() as i32;
            let shift = i32::from(down);
            c.bits(x + (w - iw) / 2 + shift, y + 6 + shift, icon, ICON);
        }
    }
    let eject: &[&str] = &["...#...", "..###..", ".#####.", "#######", ".......", "#######"];
    for (y, down) in [(0, false), (16, true)] {
        c.button(114, y, 22, 16, down);
        let shift = i32::from(down);
        c.bits(114 + 7 + shift, y + 5 + shift, eject, ICON);
    }
    c.into_image()
}

/// A button with a little lamp and a word.
fn lamp_button(c: &mut Canvas, x: i32, y: i32, w: i32, h: i32, on: bool, down: bool, label: &str) {
    c.button(x, y, w, h, down);
    let shift = i32::from(down);
    let lamp_y = y + (h - 3) / 2 + shift;
    c.rect(x + 3 + shift, lamp_y, 3, 3, if on { MINT } else { LCD_DIM });
    let text_y = y + (h - 5) / 2 + shift;
    c.text(x + 8 + shift, text_y, label, if on { ICON } else { LABEL });
}

fn shufrep() -> ColorImage {
    let mut c = Canvas::new(Sheet::Shufrep, BODY_BOTTOM);
    for (i, y) in [0, 15, 30, 45].into_iter().enumerate() {
        let on = i >= 2;
        let down = i % 2 == 1;
        lamp_button(&mut c, 0, y, 28, 15, on, down, "rep");
        lamp_button(&mut c, 28, y, 47, 15, on, down, "shuffle");
    }
    for (x, label) in [(0, "eq"), (23, "pl")] {
        lamp_button(&mut c, x, 61, 23, 12, false, false, label);
        lamp_button(&mut c, x, 73, 23, 12, true, false, label);
        lamp_button(&mut c, x + 46, 61, 23, 12, false, true, label);
        lamp_button(&mut c, x + 46, 73, 23, 12, true, true, label);
    }
    c.into_image()
}

fn posbar() -> ColorImage {
    let mut c = Canvas::new(Sheet::Posbar, BODY_BOTTOM);
    c.rect(0, 0, 248, 10, BODY_BOTTOM);
    c.lcd(0, 3, 248, 4);
    for (x, colour) in [(248, BUTTON), (278, mix(BUTTON, MINT, 0.35))] {
        c.vgradient(x, 0, 29, 10, mix(colour, LIGHT, 0.3), colour);
        c.raised(x, 0, 29, 10);
        for gx in [x + 11, x + 14, x + 17] {
            c.rect(gx, 3, 1, 4, DARK);
        }
    }
    c.into_image()
}

/// Volume (from the left) or balance (from the middle): 28 states, and the knobs.
fn slider_sheet(balance: bool) -> ColorImage {
    let mut c = Canvas::new(if balance { Sheet::Balance } else { Sheet::Volume }, BODY_BOTTOM);
    let (x0, w) = if balance { (9, 38) } else { (0, 68) };
    for frame in 0..28 {
        let y = frame * 15;
        c.rect(x0, y, w, 13, BODY_BOTTOM);
        c.lcd(x0, y + 4, w, 5);
        let level = frame as f32 / 27.0;
        // green to warm the further it goes
        let colour = mix(MINT_SOFT, Color32::from_rgb(244, 164, 96), level);
        if balance {
            let half = ((w - 2) as f32 / 2.0 * level).round() as i32;
            let mid = x0 + w / 2;
            c.rect(mid - half, y + 5, half * 2, 3, colour);
        } else {
            let len = ((w - 2) as f32 * level).round() as i32;
            c.rect(x0 + 1, y + 5, len, 3, colour);
        }
    }
    for (x, colour) in [(15, BUTTON), (0, mix(BUTTON, MINT, 0.35))] {
        c.vgradient(x, 422, 14, 11, mix(colour, LIGHT, 0.35), colour);
        c.raised(x, 422, 14, 11);
        c.rect(x + 6, 425, 2, 5, DARK);
    }
    c.into_image()
}

fn monoster() -> ColorImage {
    let mut c = Canvas::new(Sheet::Monoster, BODY_BOTTOM);
    for (y, colour) in [(0, MINT), (12, LCD_DIM)] {
        c.rect(0, y, 56, 12, BODY_BOTTOM);
        c.text(0, y + 4, "stereo", colour);
        c.text_centred(29, y + 4, 27, "mono", colour);
    }
    c.into_image()
}

fn playpaus() -> ColorImage {
    let mut c = Canvas::new(Sheet::Playpaus, LCD);
    c.bits(2, 1, &["#....", "###..", "#####", "###..", "#...."], MINT);
    c.bits(11, 2, &["##.##", "##.##", "##.##", "##.##", "##.##"], MINT);
    c.rect(20, 2, 5, 5, MINT);
    c.rect(36, 1, 2, 7, RED);
    c.rect(39, 1, 2, 7, MINT);
    c.into_image()
}

/// Seven segments in a 9 × 13 cell: a top, b top right, c bottom right, d bottom, e bottom
/// left, f top left, g middle.
fn digit(c: &mut Canvas, x: i32, lit: [bool; 7]) {
    let segments = [(2, 0, 5, 2), (7, 2, 2, 4), (7, 7, 2, 4), (2, 11, 5, 2), (0, 7, 2, 4), (0, 2, 2, 4), (2, 5, 5, 2)];
    for ((sx, sy, w, h), on) in segments.into_iter().zip(lit) {
        c.rect(x + sx, sy, w, h, if on { MINT } else { LCD_DIM });
    }
}

fn numbers() -> ColorImage {
    let mut c = Canvas::new(Sheet::Numbers, LCD);
    let lit = |d: usize| -> [bool; 7] {
        let s = ["abcdef", "bc", "abdeg", "abcdg", "bcfg", "acdfg", "acdefg", "abc", "abcdefg", "abcdfg"][d];
        std::array::from_fn(|i| s.contains(char::from(b'a' + i as u8)))
    };
    for d in 0..10 {
        digit(&mut c, d as i32 * 9, lit(d));
    }
    digit(&mut c, 90, [false; 7]);
    digit(&mut c, 99, [false, false, false, false, false, false, true]);
    c.into_image()
}

fn text() -> ColorImage {
    let mut c = Canvas::new(Sheet::Text, LCD);
    for (row, chars) in TEXT_ROWS.iter().enumerate() {
        for (col, ch) in chars.chars().enumerate() {
            if let Some(rows) = font(ch) {
                c.bits(col as i32 * 5, row as i32 * 6, &rows, MINT);
            }
        }
    }
    c.into_image()
}

/// The labels under the EQ sliders: Oxytide's own band layout.
const EQ_LABELS: [&str; 10] = ["31", "62", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];

fn eqmain() -> ColorImage {
    let mut c = Canvas::new(Sheet::Eqmain, BODY_BOTTOM);
    body(&mut c, 0, 0, 275, 116);
    // the sliders sit in grooves
    c.sunken(20, 37, 16, 65);
    for i in 0..10 {
        c.sunken(77 + i * 18, 37, 16, 65);
        let label = EQ_LABELS[i as usize];
        c.text_centred(77 + i * 18 - 4, 105, 24, label, LABEL);
    }
    c.text(17, 105, "pre", LABEL);
    for (y, label) in [(38, "+12"), (66, "+0"), (95, "-12")] {
        c.text(44 + if label.len() == 2 { 5 } else { 0 }, y, label, LABEL);
    }
    c.text(60, 105, "db", LABEL);
    for (y, active) in [(134, true), (149, false)] {
        title_strip(&mut c, 0, y, active, "equalizer");
    }
    for (y, down) in [(116, false), (125, true)] {
        c.button(0, y, 9, 9, down);
        c.bits(2 + i32::from(down), y + 2 + i32::from(down), &["#...#", ".#.#.", "..#..", ".#.#.", "#...#"], ICON);
    }
    for (x, on, down) in [(10, false, false), (69, true, false), (128, false, true), (187, true, true)] {
        lamp_button(&mut c, x, 119, 26, 12, on, down, "on");
    }
    for (x, on, down) in [(36, false, false), (95, true, false), (154, false, true), (213, true, true)] {
        lamp_button(&mut c, x, 119, 32, 12, on, down, "auto");
    }
    // 28 slider states, from all the way down to all the way up
    for frame in 0..28 {
        let x = 13 + (frame % 14) * 15;
        let y = 164 + (frame / 14) * 65;
        c.rect(x, y, 14, 63, LCD);
        c.rect(x + 6, y + 2, 2, 59, LCD_DIM);
        let level = frame as f32 / 27.0;
        let fill = (59.0 * level).round() as i32;
        let colour = mix(MINT_SOFT, Color32::from_rgb(244, 164, 96), level);
        c.rect(x + 6, y + 61 - fill, 2, fill, colour);
    }
    for (y, colour) in [(164, BUTTON), (176, mix(BUTTON, MINT, 0.35))] {
        c.vgradient(0, y, 11, 11, mix(colour, LIGHT, 0.35), colour);
        c.raised(0, y, 11, 11);
        c.rect(2, y + 5, 7, 1, DARK);
    }
    for (y, down) in [(164, false), (176, true)] {
        c.button(224, y, 44, 12, down);
        c.text_centred(224 + i32::from(down), y + 4 + i32::from(down), 44, "presets", ICON);
    }
    // graph: its background, the colours of the curve from the top, the preamp line
    c.rect(0, 294, 113, 19, LCD);
    for x in (0..113).step_by(4) {
        c.set(x, 294 + 9, LCD_DIM);
    }
    for y in 0..19 {
        let t = (y as f32 - 9.0).abs() / 9.0;
        c.set(115, 294 + y, mix(MINT, Color32::from_rgb(244, 164, 96), t));
    }
    c.rect(0, 314, 113, 1, mix(LABEL, LCD, 0.3));
    c.into_image()
}

fn pledit() -> ColorImage {
    let mut c = Canvas::new(Sheet::Pledit, BODY_BOTTOM);
    for (y, active) in [(0, true), (21, false)] {
        let (top, bottom) = if active { (TITLE_TOP, TITLE_BOTTOM) } else { (TITLE_DIM_TOP, TITLE_DIM_BOTTOM) };
        let ridge = if active { mix(LIGHT, MINT, 0.25) } else { BUTTON };
        // top left corner, title, filler, top right corner (with shade and close)
        for (x, w) in [(0, 25), (26, 100), (127, 25), (153, 25)] {
            c.vgradient(x, y, w, 20, top, bottom);
            c.rect(x, y, w, 1, if active { LIGHT } else { BUTTON });
            c.rect(x, y + 19, w, 1, DARK);
        }
        for yy in [y + 6, y + 9, y + 12] {
            c.rect(3, yy, 22, 1, ridge);
            c.rect(127, yy, 25, 1, ridge);
            c.rect(153, yy, 4, 1, ridge);
        }
        c.text_centred(26, y + 7, 100, "playlist", if active { ICON } else { LABEL });
        c.button(157, y + 3, 9, 9, false);
        c.bits(159, y + 5, &["#####", "#####", ".....", ".....", "....."], ICON);
        c.button(167, y + 3, 9, 9, false);
        c.bits(169, y + 5, &["#...#", ".#.#.", "..#..", ".#.#.", "#...#"], ICON);
    }
    // the sides; the right one holds the scroll bar's groove
    c.vgradient(0, 42, 12, 29, BODY_TOP, BODY_BOTTOM);
    c.rect(11, 42, 1, 29, DARK);
    c.vgradient(31, 42, 20, 29, BODY_TOP, BODY_BOTTOM);
    c.rect(31, 42, 1, 29, LIGHT);
    c.rect(36, 42, 10, 29, LCD);
    // scroll handle, pressed close and shade
    for (x, colour) in [(52, BUTTON), (61, mix(BUTTON, MINT, 0.35))] {
        c.vgradient(x, 53, 8, 18, mix(colour, LIGHT, 0.35), colour);
        c.raised(x, 53, 8, 18);
    }
    c.button(52, 42, 9, 9, true);
    c.bits(54, 44, &["#...#", ".#.#.", "..#..", ".#.#.", "#...#"], ICON);
    c.button(62, 42, 9, 9, true);
    c.bits(64, 44, &["#####", "#####", ".....", ".....", "....."], ICON);

    // bottom left: add, rem, sel, misc
    body(&mut c, 0, 72, 125, 38);
    for (i, label) in ["add", "rem", "sel", "misc"].iter().enumerate() {
        let x = 14 + i as i32 * 29;
        c.button(x, 72 + 8, 22, 18, false);
        c.text_centred(x, 72 + 15, 22, label, ICON);
    }
    // bottom right: running time, small transport, time, list
    body(&mut c, 126, 72, 150, 38);
    c.lcd(126 + 5, 72 + 8, 66, 10);
    c.lcd(126 + 64, 72 + 21, 30, 10);
    let mini: [(i32, &[&str]); 6] = [
        (3, &["#..#", "#.##", "####", "#.##", "#..#"]),
        (11, &["#...", "##..", "###.", "##..", "#..."]),
        (19, &["##.##", "##.##", "##.##", "##.##", "##.##"]),
        (29, &["####", "####", "####", "####", "####"]),
        (38, &["#..#", "##.#", "####", "##.#", "#..#"]),
        (47, &["..#..", ".###.", "#####", ".....", "#####"]),
    ];
    for (x, rows) in mini {
        c.bits(126 + x + 1, 72 + 24, rows, ICON);
    }
    c.button(126 + 104, 72 + 8, 22, 18, false);
    c.text_centred(126 + 104, 72 + 15, 22, "list", ICON);
    // filler pieces
    body(&mut c, 179, 0, 25, 38);
    body(&mut c, 205, 0, 75, 38);
    c.lcd(205 + 3, 3, 69, 32);

    // the menus: their bars and entries (normal, pointed at)
    let menus: [(i32, i32, &[&str]); 5] = [
        (0, 48, &["url", "dir", "file"]),
        (54, 100, &["misc", "all", "crop", "sel"]),
        (104, 150, &["inv", "none", "all"]),
        (154, 200, &["sort", "info", "opts"]),
        (204, 250, &["new", "save", "load"]),
    ];
    for (x, bar, labels) in menus {
        let rows = labels.len() as i32;
        c.rect(bar, 111, 3, rows * 18, MINT_SOFT);
        for (i, label) in labels.iter().enumerate() {
            let y = 111 + if x == 54 && i == 0 { 57 } else if x == 54 { (i as i32 - 1) * 19 } else { i as i32 * 19 };
            for (dx, hot) in [(0, false), (23, true)] {
                c.rect(x + dx, y, 22, 18, if hot { BUTTON } else { BUTTON_DOWN });
                c.raised(x + dx, y, 22, 18);
                c.text_centred(x + dx, y + 7, 22, label, if hot { MINT } else { LABEL });
            }
        }
    }
    c.into_image()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bitmap_has_winamps_size_and_the_font_every_glyph() {
        for sheet in Sheet::ALL {
            let image = super::sheet(sheet);
            assert_eq!(image.size, sheet.size(), "{sheet:?}");
            assert_eq!(image.pixels.len(), image.size[0] * image.size[1]);
        }
        for row in TEXT_ROWS {
            for ch in row.chars().filter(|c| *c != ' ') {
                assert!(font(ch).is_some(), "{ch}");
                assert!(super::super::glyph(ch).is_some(), "{ch}");
            }
        }
        // the font's rows are where `glyph` looks
        for (row, chars) in TEXT_ROWS.iter().enumerate() {
            for (col, ch) in chars.chars().enumerate().filter(|(_, c)| *c != ' ') {
                assert_eq!(super::super::glyph(ch), Some((col as u16, row as u16)), "{ch}");
            }
        }
    }
}

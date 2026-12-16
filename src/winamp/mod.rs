//! Classic Winamp skins (`.wsz`, Winamp 2.x): bitmaps of the main window, the equalizer and the
//! playlist, cut into sprites at fixed places, and a few text files with colours.
//!
//! Every bitmap a skin leaves out comes from Oxytide's own skin (`builtin`), drawn in code in the
//! same layout: Winamp's original skin belongs to its makers and is not shipped.

pub mod builtin;
pub mod zip;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use eframe::egui::{Color32, ColorImage};

/// A skin file is read up to this size; a picture in it may be this large unpacked.
pub const MAX_SKIN_FILE: usize = 16 * 1024 * 1024;
const MAX_PICTURE: usize = 4 * 1024 * 1024;
const MAX_UNPACKED: usize = 48 * 1024 * 1024;

/// The bitmaps of a skin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sheet {
    Main,
    Titlebar,
    Cbuttons,
    Shufrep,
    Posbar,
    Volume,
    Balance,
    Monoster,
    Playpaus,
    Numbers,
    Text,
    Eqmain,
    Pledit,
}

impl Sheet {
    pub const ALL: [Sheet; 13] = [
        Sheet::Main,
        Sheet::Titlebar,
        Sheet::Cbuttons,
        Sheet::Shufrep,
        Sheet::Posbar,
        Sheet::Volume,
        Sheet::Balance,
        Sheet::Monoster,
        Sheet::Playpaus,
        Sheet::Numbers,
        Sheet::Text,
        Sheet::Eqmain,
        Sheet::Pledit,
    ];

    pub fn file(self) -> &'static str {
        match self {
            Sheet::Main => "main.bmp",
            Sheet::Titlebar => "titlebar.bmp",
            Sheet::Cbuttons => "cbuttons.bmp",
            Sheet::Shufrep => "shufrep.bmp",
            Sheet::Posbar => "posbar.bmp",
            Sheet::Volume => "volume.bmp",
            Sheet::Balance => "balance.bmp",
            Sheet::Monoster => "monoster.bmp",
            Sheet::Playpaus => "playpaus.bmp",
            Sheet::Numbers => "numbers.bmp",
            Sheet::Text => "text.bmp",
            Sheet::Eqmain => "eqmain.bmp",
            Sheet::Pledit => "pledit.bmp",
        }
    }

    /// The size Winamp's own bitmap has (Oxytide's skin is drawn in it).
    pub fn size(self) -> [usize; 2] {
        match self {
            Sheet::Main => [275, 116],
            Sheet::Titlebar => [344, 87],
            Sheet::Cbuttons => [136, 36],
            Sheet::Shufrep => [92, 85],
            Sheet::Posbar => [307, 10],
            Sheet::Volume | Sheet::Balance => [68, 433],
            Sheet::Monoster => [56, 24],
            Sheet::Playpaus => [42, 9],
            Sheet::Numbers => [108, 13],
            Sheet::Text => [155, 18],
            Sheet::Eqmain => [275, 315],
            Sheet::Pledit => [280, 186],
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

/// A piece of a bitmap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sprite {
    pub sheet: Sheet,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

const fn sp(sheet: Sheet, x: u16, y: u16, w: u16, h: u16) -> Sprite {
    Sprite { sheet, x, y, w, h }
}

/// Where the pieces are in the bitmaps, as every classic skin has them.
pub mod sprites {
    use super::{sp, Sprite};
    use super::Sheet::{Balance, Cbuttons, Eqmain, Main, Monoster, Playpaus, Pledit, Posbar, Shufrep, Titlebar, Volume};

    pub const MAIN: Sprite = sp(Main, 0, 0, 275, 116);

    pub const TITLE: Sprite = sp(Titlebar, 27, 15, 275, 14);
    pub const TITLE_ACTIVE: Sprite = sp(Titlebar, 27, 0, 275, 14);
    pub const SHADE_BACK: Sprite = sp(Titlebar, 27, 42, 275, 14);
    pub const SHADE_BACK_ACTIVE: Sprite = sp(Titlebar, 27, 29, 275, 14);
    pub const OPTIONS: [Sprite; 2] = [sp(Titlebar, 0, 0, 9, 9), sp(Titlebar, 0, 9, 9, 9)];
    pub const MINIMIZE: [Sprite; 2] = [sp(Titlebar, 9, 0, 9, 9), sp(Titlebar, 9, 9, 9, 9)];
    pub const SHADE: [Sprite; 2] = [sp(Titlebar, 0, 18, 9, 9), sp(Titlebar, 9, 18, 9, 9)];
    /// The shade button while the window is shaded.
    pub const UNSHADE: [Sprite; 2] = [sp(Titlebar, 0, 27, 9, 9), sp(Titlebar, 9, 27, 9, 9)];
    pub const CLOSE: [Sprite; 2] = [sp(Titlebar, 18, 0, 9, 9), sp(Titlebar, 18, 9, 9, 9)];
    pub const CLUTTER: Sprite = sp(Titlebar, 304, 0, 8, 43);
    /// The pressed O, A, I, D and V of the clutter bar: (sprite, its top in the bar).
    pub const CLUTTER_PRESSED: [(Sprite, u16); 5] = [
        (sp(Titlebar, 304, 47, 8, 8), 3),
        (sp(Titlebar, 312, 55, 8, 7), 11),
        (sp(Titlebar, 320, 62, 8, 7), 18),
        (sp(Titlebar, 328, 69, 8, 8), 25),
        (sp(Titlebar, 336, 77, 8, 7), 33),
    ];
    pub const SHADE_POS_BACK: Sprite = sp(Titlebar, 0, 36, 17, 7);
    pub const SHADE_POS_THUMB: Sprite = sp(Titlebar, 20, 36, 3, 7);

    /// Previous, play, pause, stop, next: (normal, pressed).
    pub const TRANSPORT: [[Sprite; 2]; 5] = [
        [sp(Cbuttons, 0, 0, 23, 18), sp(Cbuttons, 0, 18, 23, 18)],
        [sp(Cbuttons, 23, 0, 23, 18), sp(Cbuttons, 23, 18, 23, 18)],
        [sp(Cbuttons, 46, 0, 23, 18), sp(Cbuttons, 46, 18, 23, 18)],
        [sp(Cbuttons, 69, 0, 23, 18), sp(Cbuttons, 69, 18, 23, 18)],
        [sp(Cbuttons, 92, 0, 22, 18), sp(Cbuttons, 92, 18, 22, 18)],
    ];
    pub const EJECT: [Sprite; 2] = [sp(Cbuttons, 114, 0, 22, 16), sp(Cbuttons, 114, 16, 22, 16)];

    /// [off, off pressed, on, on pressed]
    pub const REPEAT: [Sprite; 4] = [sp(Shufrep, 0, 0, 28, 15), sp(Shufrep, 0, 15, 28, 15), sp(Shufrep, 0, 30, 28, 15), sp(Shufrep, 0, 45, 28, 15)];
    pub const SHUFFLE: [Sprite; 4] = [sp(Shufrep, 28, 0, 47, 15), sp(Shufrep, 28, 15, 47, 15), sp(Shufrep, 28, 30, 47, 15), sp(Shufrep, 28, 45, 47, 15)];
    pub const EQ_TOGGLE: [Sprite; 4] = [sp(Shufrep, 0, 61, 23, 12), sp(Shufrep, 46, 61, 23, 12), sp(Shufrep, 0, 73, 23, 12), sp(Shufrep, 46, 73, 23, 12)];
    pub const PL_TOGGLE: [Sprite; 4] = [sp(Shufrep, 23, 61, 23, 12), sp(Shufrep, 69, 61, 23, 12), sp(Shufrep, 23, 73, 23, 12), sp(Shufrep, 69, 73, 23, 12)];

    pub const POS_BACK: Sprite = sp(Posbar, 0, 0, 248, 10);
    pub const POS_THUMB: [Sprite; 2] = [sp(Posbar, 248, 0, 29, 10), sp(Posbar, 278, 0, 29, 10)];

    /// [normal, pressed]
    pub const VOLUME_THUMB: [Sprite; 2] = [sp(Volume, 15, 422, 14, 11), sp(Volume, 0, 422, 14, 11)];
    pub const BALANCE_THUMB: [Sprite; 2] = [sp(Balance, 15, 422, 14, 11), sp(Balance, 0, 422, 14, 11)];

    /// [off, on]
    pub const STEREO: [Sprite; 2] = [sp(Monoster, 0, 12, 29, 12), sp(Monoster, 0, 0, 29, 12)];
    pub const MONO: [Sprite; 2] = [sp(Monoster, 29, 12, 27, 12), sp(Monoster, 29, 0, 27, 12)];

    pub const PLAYING: Sprite = sp(Playpaus, 0, 0, 9, 9);
    pub const PAUSED: Sprite = sp(Playpaus, 9, 0, 9, 9);
    pub const STOPPED: Sprite = sp(Playpaus, 18, 0, 9, 9);
    pub const NOT_WORKING: Sprite = sp(Playpaus, 36, 0, 3, 9);
    pub const WORKING: Sprite = sp(Playpaus, 39, 0, 3, 9);

    pub const EQ_BACK: Sprite = sp(Eqmain, 0, 0, 275, 116);
    pub const EQ_TITLE: Sprite = sp(Eqmain, 0, 149, 275, 14);
    pub const EQ_TITLE_ACTIVE: Sprite = sp(Eqmain, 0, 134, 275, 14);
    pub const EQ_THUMB: [Sprite; 2] = [sp(Eqmain, 0, 164, 11, 11), sp(Eqmain, 0, 176, 11, 11)];
    /// [off, off pressed, on, on pressed]
    pub const EQ_ON: [Sprite; 4] = [sp(Eqmain, 10, 119, 26, 12), sp(Eqmain, 128, 119, 26, 12), sp(Eqmain, 69, 119, 26, 12), sp(Eqmain, 187, 119, 26, 12)];
    pub const EQ_AUTO: [Sprite; 4] = [sp(Eqmain, 36, 119, 32, 12), sp(Eqmain, 154, 119, 32, 12), sp(Eqmain, 95, 119, 32, 12), sp(Eqmain, 213, 119, 32, 12)];
    pub const EQ_PRESETS: [Sprite; 2] = [sp(Eqmain, 224, 164, 44, 12), sp(Eqmain, 224, 176, 44, 12)];
    pub const EQ_CLOSE: [Sprite; 2] = [sp(Eqmain, 0, 116, 9, 9), sp(Eqmain, 0, 125, 9, 9)];
    pub const EQ_GRAPH: Sprite = sp(Eqmain, 0, 294, 113, 19);
    pub const EQ_GRAPH_COLORS: Sprite = sp(Eqmain, 115, 294, 1, 19);
    pub const EQ_PREAMP_LINE: Sprite = sp(Eqmain, 0, 314, 113, 1);

    /// One of the 28 backgrounds of an EQ slider (0: all the way down).
    pub const fn eq_slider(frame: u16) -> Sprite {
        sp(Eqmain, 13 + (frame % 14) * 15, 164 + (frame / 14) * 65, 14, 63)
    }

    /// One of the 28 backgrounds of the volume slider (0: silent).
    pub const fn volume(frame: u16) -> Sprite {
        sp(Volume, 0, frame * 15, 68, 13)
    }

    /// One of the 28 backgrounds of the balance slider (0: centre).
    pub const fn balance(frame: u16) -> Sprite {
        sp(Balance, 9, frame * 15, 38, 13)
    }

    /// [normal, active window]
    pub const PL_TOP_LEFT: [Sprite; 2] = [sp(Pledit, 0, 21, 25, 20), sp(Pledit, 0, 0, 25, 20)];
    pub const PL_TITLE: [Sprite; 2] = [sp(Pledit, 26, 21, 100, 20), sp(Pledit, 26, 0, 100, 20)];
    pub const PL_TOP_TILE: [Sprite; 2] = [sp(Pledit, 127, 21, 25, 20), sp(Pledit, 127, 0, 25, 20)];
    pub const PL_TOP_RIGHT: [Sprite; 2] = [sp(Pledit, 153, 21, 25, 20), sp(Pledit, 153, 0, 25, 20)];
    pub const PL_LEFT_TILE: Sprite = sp(Pledit, 0, 42, 12, 29);
    pub const PL_RIGHT_TILE: Sprite = sp(Pledit, 31, 42, 20, 29);
    pub const PL_BOTTOM_LEFT: Sprite = sp(Pledit, 0, 72, 125, 38);
    pub const PL_BOTTOM_RIGHT: Sprite = sp(Pledit, 126, 72, 150, 38);
    pub const PL_SCROLL: [Sprite; 2] = [sp(Pledit, 52, 53, 8, 18), sp(Pledit, 61, 53, 8, 18)];
    pub const PL_CLOSE_PRESSED: Sprite = sp(Pledit, 52, 42, 9, 9);

    /// The menus under the playlist's buttons: their bar, and the entries from the top
    /// ([normal, pointed at]).
    pub const PL_ADD_MENU: (Sprite, [[Sprite; 2]; 3]) = (
        sp(Pledit, 48, 111, 3, 54),
        [
            [sp(Pledit, 0, 111, 22, 18), sp(Pledit, 23, 111, 22, 18)],
            [sp(Pledit, 0, 130, 22, 18), sp(Pledit, 23, 130, 22, 18)],
            [sp(Pledit, 0, 149, 22, 18), sp(Pledit, 23, 149, 22, 18)],
        ],
    );
    pub const PL_REM_MENU: (Sprite, [[Sprite; 2]; 4]) = (
        sp(Pledit, 100, 111, 3, 72),
        [
            [sp(Pledit, 54, 168, 22, 18), sp(Pledit, 77, 168, 22, 18)],
            [sp(Pledit, 54, 111, 22, 18), sp(Pledit, 77, 111, 22, 18)],
            [sp(Pledit, 54, 130, 22, 18), sp(Pledit, 77, 130, 22, 18)],
            [sp(Pledit, 54, 149, 22, 18), sp(Pledit, 77, 149, 22, 18)],
        ],
    );
    pub const PL_SEL_MENU: (Sprite, [[Sprite; 2]; 3]) = (
        sp(Pledit, 150, 111, 3, 54),
        [
            [sp(Pledit, 104, 111, 22, 18), sp(Pledit, 127, 111, 22, 18)],
            [sp(Pledit, 104, 130, 22, 18), sp(Pledit, 127, 130, 22, 18)],
            [sp(Pledit, 104, 149, 22, 18), sp(Pledit, 127, 149, 22, 18)],
        ],
    );
    pub const PL_MISC_MENU: (Sprite, [[Sprite; 2]; 3]) = (
        sp(Pledit, 200, 111, 3, 54),
        [
            [sp(Pledit, 154, 111, 22, 18), sp(Pledit, 177, 111, 22, 18)],
            [sp(Pledit, 154, 130, 22, 18), sp(Pledit, 177, 130, 22, 18)],
            [sp(Pledit, 154, 149, 22, 18), sp(Pledit, 177, 149, 22, 18)],
        ],
    );
    pub const PL_LIST_MENU: (Sprite, [[Sprite; 2]; 3]) = (
        sp(Pledit, 250, 111, 3, 54),
        [
            [sp(Pledit, 204, 111, 22, 18), sp(Pledit, 227, 111, 22, 18)],
            [sp(Pledit, 204, 130, 22, 18), sp(Pledit, 227, 130, 22, 18)],
            [sp(Pledit, 204, 149, 22, 18), sp(Pledit, 227, 149, 22, 18)],
        ],
    );
}

/// Where a character is in `text.bmp` (column, row); `None`: not there (drawn as a space).
pub fn glyph(c: char) -> Option<(u16, u16)> {
    let c = c.to_ascii_lowercase();
    let at = match c {
        'a'..='z' => (c as u16 - 'a' as u16, 0),
        '"' => (26, 0),
        '@' => (27, 0),
        ' ' => (30, 0),
        '0'..='9' => (c as u16 - '0' as u16, 1),
        '…' => (10, 1),
        '.' => (11, 1),
        ':' => (12, 1),
        '(' | '<' | '{' => (13, 1),
        ')' | '>' | '}' => (14, 1),
        '-' | '–' | '—' => (15, 1),
        '\'' | '`' | '’' => (16, 1),
        '!' => (17, 1),
        '_' => (18, 1),
        '+' => (19, 1),
        '\\' => (20, 1),
        '/' => (21, 1),
        '[' => (22, 1),
        ']' => (23, 1),
        '^' => (24, 1),
        '&' => (25, 1),
        '%' => (26, 1),
        ',' => (27, 1),
        '=' => (28, 1),
        '$' => (29, 1),
        '#' => (30, 1),
        'å' | 'Å' => (0, 2),
        'ö' | 'Ö' => (1, 2),
        'ä' | 'Ä' => (2, 2),
        '?' => (3, 2),
        '*' => (4, 2),
        _ => return fold(c).and_then(glyph),
    };
    Some(at)
}

/// A letter with an accent as the plain letter (the skin font has only a few).
fn fold(c: char) -> Option<char> {
    let plain = match c {
        'à' | 'á' | 'â' | 'ã' | 'À' | 'Á' | 'Â' | 'Ã' => 'a',
        'ç' | 'Ç' => 'c',
        'è' | 'é' | 'ê' | 'ë' | 'È' | 'É' | 'Ê' | 'Ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'Ì' | 'Í' | 'Î' | 'Ï' => 'i',
        'ñ' | 'Ñ' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ø' | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ø' => 'o',
        'ù' | 'ú' | 'û' | 'ü' | 'Ù' | 'Ú' | 'Û' | 'Ü' => 'u',
        'ý' | 'ÿ' | 'Ý' => 'y',
        'ß' => 's',
        _ => return None,
    };
    Some(plain)
}

/// The colours of the playlist (`pledit.txt`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListColors {
    pub normal: Color32,
    pub current: Color32,
    pub normal_bg: Color32,
    pub selected_bg: Color32,
}

/// A skin, ready to draw: every bitmap (the skin's own or Oxytide's) and its colours.
pub struct Skin {
    pub name: String,
    pub sheets: Vec<ColorImage>,
    /// `nums_ex.bmp` (with a real minus) instead of `numbers.bmp`.
    pub nums_ex: bool,
    /// `viscolor.txt`: background, dots, 16 spectrum colours from the top, 5 oscilloscope
    /// colours, the peaks.
    pub vis: [Color32; 24],
    pub list: ListColors,
}

impl Skin {
    pub fn builtin() -> Self {
        // the built-in numbers have the minus at the end, like `nums_ex.bmp`
        let sheets: Vec<ColorImage> = Sheet::ALL.iter().map(|s| builtin::sheet(*s)).collect();
        Self { name: "Oxytide".into(), sheets, nums_ex: true, vis: builtin::VIS, list: builtin::LIST }
    }

    /// A `.wsz` file.
    pub fn open(path: &Path) -> Result<Self> {
        let meta = std::fs::metadata(path).with_context(|| format!("opening {}", path.display()))?;
        if meta.len() > MAX_SKIN_FILE as u64 {
            anyhow::bail!("the skin file is larger than 16 MB");
        }
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let name = path.file_stem().map_or_else(|| "Skin".into(), |s| s.to_string_lossy().into_owned());
        Self::from_archive(&name, &bytes)
    }

    pub fn from_archive(name: &str, bytes: &[u8]) -> Result<Self> {
        let files = zip::files(bytes, MAX_PICTURE, MAX_UNPACKED)?;
        // by the name alone, whatever its case and folder
        let find = |wanted: &str| {
            files
                .iter()
                .find(|(n, _)| n.rsplit('/').next().is_some_and(|base| base.eq_ignore_ascii_case(wanted)))
                .map(|(_, data)| data.as_slice())
        };
        let mut skin = Self::builtin();
        skin.name = name.to_string();
        let mut found = 0;
        for sheet in Sheet::ALL {
            let wanted = if sheet == Sheet::Numbers { "nums_ex.bmp" } else { sheet.file() };
            let mut data = find(wanted);
            if sheet == Sheet::Numbers {
                skin.nums_ex = data.is_some();
                if data.is_none() {
                    data = find("numbers.bmp");
                }
            }
            // without a balance bitmap Winamp uses the volume one
            if sheet == Sheet::Balance && data.is_none() {
                data = find("volume.bmp");
            }
            let Some(data) = data else {
                if sheet == Sheet::Numbers {
                    skin.nums_ex = true;
                }
                continue;
            };
            match decode(data) {
                Ok(image) => {
                    skin.sheets[sheet.index()] = image;
                    found += 1;
                }
                Err(e) => log::warn!("skin {name}: {}: {e:#}", sheet.file()),
            }
        }
        if found == 0 {
            anyhow::bail!("there is no Winamp skin in this file");
        }
        if let Some(text) = find("viscolor.txt") {
            skin.vis = vis_colors(&String::from_utf8_lossy(text), builtin::VIS);
        }
        if let Some(text) = find("pledit.txt") {
            skin.list = list_colors(&String::from_utf8_lossy(text), builtin::LIST);
        }
        Ok(skin)
    }
}

/// A bitmap of a skin (BMP, some skins have PNGs with that name), not larger than Winamp's
/// own pictures could sensibly be.
fn decode(data: &[u8]) -> Result<ColorImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().context("reading the picture")?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    let rgba = reader.decode().context("decoding the picture")?.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    // skins have no transparency: some BMP writers leave the alpha byte at zero
    let pixels = rgba.pixels().map(|p| Color32::from_rgb(p[0], p[1], p[2])).collect();
    Ok(ColorImage { size, pixels })
}

/// `viscolor.txt`: one colour a line, "r,g,b" with anything after it.
fn vis_colors(text: &str, fallback: [Color32; 24]) -> [Color32; 24] {
    let mut out = fallback;
    let mut i = 0;
    for line in text.lines() {
        if i >= out.len() {
            break;
        }
        let numbers: Vec<u8> = line
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .take(3)
            .filter_map(|s| s.parse::<u16>().ok().map(|v| v.min(255) as u8))
            .collect();
        if let [r, g, b] = numbers[..] {
            out[i] = Color32::from_rgb(r, g, b);
            i += 1;
        }
    }
    out
}

/// `pledit.txt`: an INI file with the playlist colours as `#RRGGBB`.
fn list_colors(text: &str, fallback: ListColors) -> ListColors {
    let mut out = fallback;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim().trim_start_matches('#');
        let Some(color) = value.get(..6).and_then(|hex| u32::from_str_radix(hex, 16).ok()) else { continue };
        let [_, r, g, b] = color.to_be_bytes();
        let color = Color32::from_rgb(r, g, b);
        match key.trim().to_ascii_lowercase().as_str() {
            "normal" => out.normal = color,
            "current" => out.current = color,
            "normalbg" => out.normal_bg = color,
            "selectedbg" => out.selected_bg = color,
            _ => {}
        }
    }
    out
}

/// Where loaded skins are kept.
pub fn skins_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("oxytide").join("skins")
}

/// The skins in the folder, by name.
pub fn installed() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(skins_dir()).map_or_else(
        |_| Vec::new(),
        |dir| {
            dir.filter_map(Result::ok)
                .filter_map(|e| {
                    let path = e.path();
                    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
                    (ext == "wsz" || ext == "zip").then(|| path.file_name()?.to_str().map(str::to_string))?
                })
                .collect()
        },
    );
    names.sort_by_key(|n| n.to_lowercase());
    names
}

/// Copy a skin into the folder (so it stays when the original moves) and give its file name.
pub fn install(from: &Path) -> Result<String> {
    // it must open as a skin before it is kept
    Skin::open(from)?;
    let name = from.file_name().and_then(|n| n.to_str()).context("the file has no usable name")?.to_string();
    let dir = skins_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let to = dir.join(&name);
    if to != from {
        std::fs::copy(from, &to).with_context(|| format!("copying the skin to {}", dir.display()))?;
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bmp(w: u32, h: u32, color: [u8; 3]) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(w, h, image::Rgb(color));
        let mut out = std::io::Cursor::new(Vec::new());
        image.write_to(&mut out, image::ImageFormat::Bmp).unwrap();
        out.into_inner()
    }

    #[test]
    fn a_skin_takes_its_own_bitmaps_and_oxytides_for_the_rest() {
        let main = bmp(275, 116, [10, 20, 30]);
        let volume = bmp(68, 433, [200, 0, 0]);
        let zip = zip::tests::archive(&[
            ("MySkin/Main.BMP", &main),
            ("MySkin/VOLUME.bmp", &volume),
            ("MySkin/viscolor.txt", b"0,0,0, // background\n24,33,41\n"),
            ("MySkin/pledit.txt", b"[Text]\r\nNormal=#00FF00\r\nCurrent=#FFFFFF\r\nNormalBG=#000000\r\nSelectedBG=#0000C6\r\n"),
        ]);
        let skin = Skin::from_archive("My", &zip).unwrap();
        let main = &skin.sheets[Sheet::Main.index()];
        assert_eq!(main.size, [275, 116]);
        assert_eq!(main.pixels[0], Color32::from_rgb(10, 20, 30));
        // no balance.bmp: the volume bitmap stands in
        assert_eq!(skin.sheets[Sheet::Balance.index()].pixels[0], Color32::from_rgb(200, 0, 0));
        // the rest is Oxytide's
        assert_eq!(skin.sheets[Sheet::Text.index()].size, Sheet::Text.size());
        assert_eq!(skin.vis[1], Color32::from_rgb(24, 33, 41));
        assert_eq!(skin.vis[2], builtin::VIS[2]);
        assert_eq!(skin.list.selected_bg, Color32::from_rgb(0, 0, 0xC6));
        assert_eq!(skin.list.normal, Color32::from_rgb(0, 255, 0));
    }

    /// `OXYTIDE_TEST_SKINS=<folder of .wsz files> cargo test real_skins -- --ignored --nocapture`
    #[test]
    #[ignore = "needs skin files"]
    fn real_skins_open() {
        let dir = std::env::var("OXYTIDE_TEST_SKINS").unwrap();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let skin = Skin::open(&path).unwrap();
            let sizes: Vec<String> = skin.sheets.iter().map(|s| format!("{}x{}", s.size[0], s.size[1])).collect();
            println!("{}: nums_ex {} vis0 {:?} list {:?}\n  {}", skin.name, skin.nums_ex, skin.vis[0], skin.list, sizes.join(" "));
        }
    }

    #[test]
    fn files_without_a_skin_are_refused() {
        let zip = zip::tests::archive(&[("readme.txt", b"hello")]);
        assert!(Skin::from_archive("x", &zip).is_err());
        let zip = zip::tests::archive(&[("main.bmp", b"not a picture")]);
        assert!(Skin::from_archive("x", &zip).is_err());
    }

    #[test]
    fn the_skin_font_has_every_character_somewhere() {
        assert_eq!(glyph('A'), Some((0, 0)));
        assert_eq!(glyph('z'), Some((25, 0)));
        assert_eq!(glyph('7'), Some((7, 1)));
        assert_eq!(glyph(':'), Some((12, 1)));
        assert_eq!(glyph('é'), glyph('e'));
        assert_eq!(glyph('Ö'), Some((1, 2)));
        assert_eq!(glyph('漢'), None);
    }

    #[test]
    fn every_sprite_lies_inside_its_bitmap() {
        use sprites::*;
        let mut all = vec![MAIN, TITLE, TITLE_ACTIVE, SHADE_BACK, SHADE_BACK_ACTIVE, CLUTTER, SHADE_POS_BACK, SHADE_POS_THUMB, POS_BACK, PLAYING, PAUSED, STOPPED, NOT_WORKING, WORKING];
        all.extend([EQ_BACK, EQ_TITLE, EQ_TITLE_ACTIVE, EQ_GRAPH, EQ_GRAPH_COLORS, EQ_PREAMP_LINE, PL_LEFT_TILE, PL_RIGHT_TILE, PL_BOTTOM_LEFT, PL_BOTTOM_RIGHT, PL_CLOSE_PRESSED]);
        all.extend(OPTIONS.iter().chain(&MINIMIZE).chain(&SHADE).chain(&UNSHADE).chain(&CLOSE).chain(&EJECT).chain(&POS_THUMB));
        all.extend(REPEAT.iter().chain(&SHUFFLE).chain(&EQ_TOGGLE).chain(&PL_TOGGLE).chain(&EQ_ON).chain(&EQ_AUTO));
        all.extend(VOLUME_THUMB.iter().chain(&BALANCE_THUMB).chain(&STEREO).chain(&MONO).chain(&EQ_THUMB).chain(&EQ_PRESETS).chain(&EQ_CLOSE));
        all.extend(PL_TOP_LEFT.iter().chain(&PL_TITLE).chain(&PL_TOP_TILE).chain(&PL_TOP_RIGHT).chain(&PL_SCROLL));
        all.extend(TRANSPORT.iter().flatten());
        all.extend(CLUTTER_PRESSED.iter().map(|(s, _)| *s));
        all.extend((0..28).flat_map(|f| [eq_slider(f), volume(f), balance(f)]));
        all.push(PL_ADD_MENU.0);
        all.extend(PL_ADD_MENU.1.iter().chain(&PL_SEL_MENU.1).chain(&PL_MISC_MENU.1).chain(&PL_LIST_MENU.1).chain(&PL_REM_MENU.1).flatten());
        for s in all {
            let [w, h] = s.sheet.size();
            assert!(usize::from(s.x + s.w) <= w && usize::from(s.y + s.h) <= h, "{s:?} outside {w}x{h}");
        }
    }
}

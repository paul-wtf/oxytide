//! Synced lyrics: the line that is sung is bright from the moment it begins, the
//! rest fades with the distance and the whole column glides instead of jumping.
//! TIDAL times whole lines, and so does this view.

use eframe::egui::{self, Color32, FontId, Pos2, Rect};

use crate::ui::{self, TEXT};

/// One timed line of lyrics. An empty `words` list is an instrumental break.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub start: f64,
    /// When the next line begins (or a guess for the last one).
    pub end: f64,
    /// The words of the line, for wrapping it.
    pub words: Vec<String>,
}

/// Turn the timed lines of an LRC file into lines with an end.
pub fn build(synced: &[(f64, String)], duration: f64) -> Vec<Line> {
    synced
        .iter()
        .enumerate()
        .map(|(i, (start, text))| {
            let next = synced.get(i + 1).map_or_else(|| (*start + 6.0).max(duration), |(t, _)| *t);
            Line { start: *start, end: next.max(*start + 0.1), words: text.split_whitespace().map(str::to_string).collect() }
        })
        .collect()
}

/// The line being sung at `time` (a little early, so the eye can follow), if any has begun.
pub fn active_line(lines: &[Line], time: f64) -> Option<usize> {
    lines.partition_point(|l| l.start <= time).checked_sub(1)
}

// ---------------------------------------------------------------------------- view

const FONT_SIZE: f32 = 32.0;
const ROW_HEIGHT: f32 = 42.0;
const LINE_GAP: f32 = 26.0;
/// Space left of the text (the column keeps the place it always had).
const TEXT_INSET: f32 = 36.0;
/// The glow around the sung line: rings of faint copies (distance in points, opacity).
const GLOW: [(f32, f32); 2] = [(1.3, 0.016), (3.6, 0.007)];
/// Seconds after the last manual scroll before the column follows the song again.
const MANUAL_HOLD: f64 = 2.8;

struct WordBox {
    x: f32,
    y: f32,
}

struct LineLayout {
    top: f32,
    height: f32,
    words: Vec<WordBox>,
}

/// The state of the lyrics column.
#[derive(Default)]
pub struct View {
    /// The song these lines belong to.
    pub track: Option<u64>,
    pub lines: Vec<Line>,
    layout: Vec<LineLayout>,
    layout_width: f32,
    /// Content coordinate shown at the top of the column.
    scroll: f32,
    follow_after: f64,
    started: bool,
    /// Lines far from the sung one are softly blurred.
    pub depth: bool,
}

impl View {
    pub fn set(&mut self, track: u64, synced: &[(f64, String)], duration: f64) {
        self.track = Some(track);
        self.lines = build(synced, duration);
        self.layout.clear();
        self.layout_width = 0.0;
        self.started = false;
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn lay_out(&mut self, ui: &egui::Ui, width: f32) {
        let font = FontId::proportional(FONT_SIZE);
        let measure = |text: &str| ui.painter().layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE).size().x;
        let space = measure("a a") - measure("aa");
        let mut top = 0.0;
        self.layout.clear();
        for line in &self.lines {
            let mut words = Vec::with_capacity(line.words.len());
            let (mut x, mut row) = (0.0_f32, 0.0_f32);
            for w in &line.words {
                let ww = measure(w);
                if x > 0.0 && x + ww > width {
                    x = 0.0;
                    row += 1.0;
                }
                words.push(WordBox { x, y: row * ROW_HEIGHT });
                x += ww + space;
            }
            let height = if line.words.is_empty() { ROW_HEIGHT * 0.8 } else { (row + 1.0) * ROW_HEIGHT };
            self.layout.push(LineLayout { top, height, words });
            top += height + LINE_GAP;
        }
        self.layout_width = width;
    }

    /// Draw the column into the space that is left; returns the time of a clicked line.
    pub fn show(&mut self, ui: &mut egui::Ui, time: f64, playing: bool) -> Option<f64> {
        let rect = ui.available_rect_before_wrap();
        ui.allocate_rect(rect, egui::Sense::hover());
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        let dt = ctx.input(|i| i.stable_dt).min(0.05);
        let inner = Rect::from_min_max(rect.min + egui::vec2(TEXT_INSET, 0.0), rect.max - egui::vec2(24.0, 0.0));
        if (inner.width() - self.layout_width).abs() > 0.5 || self.layout.len() != self.lines.len() {
            self.lay_out(ui, inner.width());
        }
        if self.layout.is_empty() {
            return None;
        }
        let painter = ui.painter_at(rect);

        // where the column wants to be: the sung line a bit above the middle
        let active = active_line(&self.lines, time + 0.25);
        let sung_now = active_line(&self.lines, time);
        let focus_y = rect.height() * 0.40;
        let target = match active {
            Some(i) => self.layout[i].top + self.layout[i].height * 0.5 - focus_y,
            None => -focus_y + 40.0,
        };
        // the wheel scrolls by hand for a moment
        let layer = ui.layer_id();
        let over = ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| rect.contains(p) && ctx.layer_id_at(p).is_none_or(|l| l == layer));
        let wheel = if over { ctx.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
        if wheel != 0.0 {
            self.scroll -= wheel;
            self.follow_after = now + MANUAL_HOLD;
            ctx.request_repaint();
        }
        let content_end = self.layout.last().map_or(0.0, |l| l.top + l.height);
        if !self.started {
            self.scroll = target;
            self.started = true;
        } else if now >= self.follow_after {
            let k = 1.0 - (-dt * 6.5).exp();
            self.scroll += (target - self.scroll) * k;
            if (target - self.scroll).abs() > 0.3 {
                ctx.request_repaint();
            }
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.scroll = self.scroll.clamp(-rect.height() * 0.6, content_end + rect.height() * 0.2);

        let font = FontId::proportional(FONT_SIZE);
        let pointer = ctx.input(|i| i.pointer.hover_pos()).filter(|&p| ctx.layer_id_at(p).is_none_or(|l| l == layer));
        let mut seek = None;
        let view_mid = rect.height() * 0.5;

        for (i, (line, lay)) in self.lines.iter().zip(&self.layout).enumerate() {
            let y0 = rect.top() + lay.top - self.scroll;
            if y0 > rect.bottom() + 40.0 || y0 + lay.height < rect.top() - 40.0 {
                continue;
            }
            // brightness by distance from the middle of the column, fading out at both edges
            let dist = ((y0 + lay.height * 0.5 - rect.top() - view_mid).abs() / rect.height()).clamp(0.0, 1.0);
            let falloff = 1.0 - smoothstep(0.0, 0.62, dist);
            let edge = smoothstep(rect.top(), rect.top() + 70.0, y0 + lay.height * 0.5).min(1.0 - smoothstep(rect.bottom() - 90.0, rect.bottom(), y0 + lay.height * 0.5));
            // the scroll leads a little, but the highlighting follows the singing exactly, so the
            // last words of a line are not greyed out before they are sung
            let is_active = sung_now == Some(i);
            let line_rect = Rect::from_min_size(Pos2::new(inner.left(), y0), egui::vec2(inner.width(), lay.height));
            // only the part inside the column takes clicks: a line that scrolls past the top edge
            // must not cover the tabs (Lyrics / Credits) above it
            let hit = line_rect.expand2(egui::vec2(8.0, LINE_GAP * 0.5)).intersect(rect);
            let hovered = hit.is_positive() && pointer.is_some_and(|p| hit.contains(p));
            if hit.is_positive() {
                let resp = ui.interact(hit, egui::Id::new(("lyric", i)), egui::Sense::click());
                if resp.hovered() {
                    ui::pointer_on_hover(&resp);
                }
                if resp.clicked() {
                    seek = Some(line.start);
                }
            }
            // the other lines stay well below the sung one, so it stands out at a glance
            let base = (0.14 + 0.15 * falloff + if hovered { 0.16 } else { 0.0 }).clamp(0.0, 1.0) * edge;

            if line.words.is_empty() {
                // instrumental break: three dots that light up one after the other
                let p = ((time - line.start) / (line.end - line.start).max(0.1)).clamp(0.0, 1.0) as f32;
                for k in 0..3 {
                    let lit = if is_active { (p * 3.0 - k as f32).clamp(0.0, 1.0) } else { 0.0 };
                    let a = (base + (1.0 - base) * lit * 0.9) * edge;
                    let r = 5.0 + 1.5 * lit;
                    painter.circle_filled(Pos2::new(inner.left() + 10.0 + k as f32 * 22.0, y0 + lay.height * 0.5), r, with_alpha_f(TEXT, a));
                }
                continue;
            }

            for (w, b) in line.words.iter().zip(&lay.words) {
                let pos = Pos2::new(inner.left() + b.x, y0 + b.y);
                let dim = with_alpha_f(TEXT, base);
                if !is_active {
                    // far from the sung line the words go out of focus: a ring of faint copies
                    let blur = if self.depth { smoothstep(0.14, 0.60, dist) * 3.6 } else { 0.0 };
                    if blur > 0.5 {
                        painter.text(pos, egui::Align2::LEFT_TOP, w, font.clone(), with_alpha_f(TEXT, base * 0.10));
                        for k in 0..8 {
                            let a = k as f32 * std::f32::consts::FRAC_PI_4;
                            painter.text(pos + egui::vec2(a.cos(), a.sin()) * blur, egui::Align2::LEFT_TOP, w, font.clone(), with_alpha_f(TEXT, base * 0.022));
                        }
                    } else {
                        painter.text(pos, egui::Align2::LEFT_TOP, w, font.clone(), dim);
                    }
                    continue;
                }
                // the sung line is bright from its first moment, with a faint glow around it
                for (radius, alpha) in GLOW {
                    for k in 0..8 {
                        let a = k as f32 * std::f32::consts::FRAC_PI_4;
                        painter.text(pos + egui::vec2(a.cos(), a.sin()) * radius, egui::Align2::LEFT_TOP, w, font.clone(), with_alpha_f(TEXT, alpha * edge));
                    }
                }
                painter.text(pos, egui::Align2::LEFT_TOP, w, font.clone(), with_alpha_f(TEXT, edge));
            }
        }
        if playing || active.is_some() && now < self.follow_after {
            ctx.request_repaint();
        }
        seek
    }
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn with_alpha_f(c: Color32, a: f32) -> Color32 {
    ui::with_alpha(c, (a.clamp(0.0, 1.0) * 255.0) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_end_where_the_next_begins_and_empty_ones_are_breaks() {
        let lines = build(&[(10.0, "So send a signal".into()), (14.0, String::new()), (20.0, "Next line".into())], 200.0);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].words, ["So", "send", "a", "signal"]);
        assert!((lines[0].end - 14.0).abs() < 1e-9);
        assert!(lines[1].words.is_empty(), "an empty line is a break");
        assert!((lines[2].end - 200.0).abs() < 1e-9, "the last one lasts until the song ends");
    }

    #[test]
    fn finds_the_sung_line() {
        let lines = build(&[(5.0, "a".into()), (10.0, "b".into()), (15.0, "c".into())], 100.0);
        assert_eq!(active_line(&lines, 2.0), None);
        assert_eq!(active_line(&lines, 5.0), Some(0));
        assert_eq!(active_line(&lines, 12.0), Some(1));
        assert_eq!(active_line(&lines, 99.0), Some(2));
    }
}

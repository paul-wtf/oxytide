//! The equaliser page: presets, the response graph with spectrum analyser and draggable band
//! nodes, the editor of the chosen band, and faders with preamp and an output meter.

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Mesh, Rect,
    Response, RichText, Sense, Shape, Stroke, Ui,
};

use crate::eq::{
    self, curve_freq, Band, FilterKind, UserPreset, MAX_FREQ, MAX_GAIN_DB, MAX_PREAMP_DB, MAX_Q,
    MIN_FREQ, MIN_Q, NUM_BANDS, SPEC_BINS,
};
use crate::ui::{
    from_hsl, pill, pointer_on_hover, to_hsl, with_alpha, accent, plot_background, BG, CARD_HOVER, DANGER, LINE, OK, TEXT,
    TEXT_DIM, WARN,
};

use super::settings_kit::{divider, note, row, section, switch_row};
use super::App;

const DB_RANGE: f32 = MAX_GAIN_DB;
/// How many dB the graph shows above and below 0: a little more than a band can do, so that a
/// band at its limit and the curve's glow are not cut off at the edge.
const SHOWN_DB: f32 = DB_RANGE + 2.5;
/// The spectrum's range: from this quiet up to the loudest the analyser reports (+6 dB).
const SPECTRUM_FLOOR_DB: f32 = -90.0;
const SPECTRUM_TOP_DB: f32 = 6.0;
const CURVE_POINTS: usize = 260;
const GRAPH_HEIGHT: f32 = 270.0;
const FADER_HEIGHT: f32 = 160.0;

/// The colour of a band: the accent (which follows the cover, like the rest of the app), its hue
/// turned a little from band to band so that neighbours stay apart.
fn band_color(index: usize) -> Color32 {
    let at = index as f32 / (NUM_BANDS - 1).max(1) as f32;
    let (hue, sat, light) = to_hsl(accent());
    from_hsl(hue + (at - 0.5) * 0.16, sat.clamp(0.45, 0.85), light.clamp(0.6, 0.76))
}

fn freq_label(freq: f32) -> String {
    if freq >= 1000.0 {
        let k = freq / 1000.0;
        if (k - k.round()).abs() < 0.05 {
            format!("{}k", k.round() as i32)
        } else {
            format!("{k:.1}k")
        }
    } else {
        format!("{}", freq.round() as i32)
    }
}

fn db_label(db: f32) -> String {
    if db.abs() < 0.05 {
        "0.0".to_string()
    } else {
        format!("{db:+.1}")
    }
}

/// A chip as wide as its label.
fn chip(ui: &mut Ui, label: &str, active: bool) -> Response {
    let width = ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(12.5), TEXT).size().x + 26.0;
    pill(ui, label, active, width)
}

impl App {
    pub(super) fn equalizer_view(&mut self, ui: &mut Ui) {
        let mut changed = false;

        // the title, with the switch for the whole equaliser
        ui.horizontal(|ui| {
            ui.label(RichText::new("Equalizer").size(25.0).strong().color(TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                changed |= crate::ui::switch(ui, &mut self.cfg.eq.enabled).changed();
                let state = if self.cfg.eq.enabled { "On" } else { "Off" };
                ui.label(RichText::new(state).size(14.0).color(if self.cfg.eq.enabled { accent() } else { TEXT_DIM }));
            });
        });
        ui.add_space(3.0);
        note(ui, "Ten parametric bands, with a limiter so that boosting never clips.");
        ui.add_space(18.0);

        section(ui, "Presets", |ui| changed |= self.eq_presets(ui));
        section(ui, "Response", |ui| {
            changed |= self.eq_graph(ui);
            divider(ui);
            changed |= self.eq_band_editor(ui);
        });
        section(ui, "Bands", |ui| changed |= self.eq_faders(ui));
        note(ui, "Graph: drag a point for frequency and gain · mouse wheel: width (Q) · double-click: gain to 0 · right-click: band on or off.");

        if changed {
            self.cfg.eq = self.cfg.eq.clone().clamped();
            self.eq_shared.update(&self.cfg.eq);
            self.touch();
        }
    }

    // ---------------------------------------------------------------- presets

    /// The built-in presets and the saved ones as chips; saving the current bands under a name.
    fn eq_presets(&mut self, ui: &mut Ui) -> bool {
        let current = self.cfg.eq.preset_name().map(str::to_string);
        let mut pick_builtin: Option<usize> = None;
        let mut pick_user: Option<usize> = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for (i, preset) in eq::presets().iter().enumerate() {
                if chip(ui, preset.name, current.as_deref() == Some(preset.name)).clicked() {
                    pick_builtin = Some(i);
                }
            }
            if current.is_none() {
                // what the bands are now: no preset, but chosen all the same
                chip(ui, "Custom", true).on_hover_text("The bands are set by hand. Save them below to keep them as a preset.");
            }
        });
        let mut changed = false;
        if let Some(i) = pick_builtin {
            self.cfg.eq.apply_gains(&eq::presets()[i].gains);
            self.cfg.eq.enabled = true;
            changed = true;
        }
        if !self.cfg.eq.user_presets.is_empty() {
            ui.add_space(10.0);
            ui.label(RichText::new("Yours").size(12.5).color(TEXT_DIM));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (i, preset) in self.cfg.eq.user_presets.iter().enumerate() {
                    if chip(ui, &preset.name, current.as_deref() == Some(preset.name.as_str())).clicked() {
                        pick_user = Some(i);
                    }
                }
            });
        }
        if let Some(i) = pick_user {
            let preset = self.cfg.eq.user_presets[i].clone();
            self.cfg.eq.bands = preset.bands;
            self.cfg.eq.preamp_db = preset.preamp_db;
            self.cfg.eq.enabled = true;
            changed = true;
        }
        divider(ui);
        let current_user = current.as_ref().and_then(|n| self.cfg.eq.user_presets.iter().position(|p| &p.name == n));
        let name = self.eq_new_name.trim().to_string();
        let (save, delete) = row(ui, "Save as a preset", "Keeps the bands as they are now under a name of your own.", |ui| {
            let save = ui.add_enabled_ui(!name.is_empty(), |ui| crate::ui::action_button(ui, crate::ui::icons::FLOPPY_DISK, "Save", false)).inner.clicked();
            crate::ui::glass_input(ui, egui::Id::new("eq_preset_name"), &mut self.eq_new_name, "Name", 170.0, 1, 14.0);
            let delete = current_user.is_some() && crate::ui::action_button(ui, crate::ui::icons::TRASH, "Delete", false).on_hover_text("Delete this saved preset").clicked();
            (save, delete)
        });
        if save {
            let preset = UserPreset { name: name.clone(), preamp_db: self.cfg.eq.preamp_db, bands: self.cfg.eq.bands };
            match self.cfg.eq.user_presets.iter_mut().find(|p| p.name == name) {
                Some(existing) => *existing = preset,
                None => self.cfg.eq.user_presets.push(preset),
            }
            self.eq_new_name.clear();
            changed = true;
        }
        if let (true, Some(index)) = (delete, current_user) {
            self.cfg.eq.user_presets.remove(index);
            changed = true;
        }
        changed
    }

    // ------------------------------------------------------------------ graph

    /// The response of all bands over the spectrum of what plays, with a point per band to drag.
    fn eq_graph(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        let (resp, painter) = ui.allocate_painter(vec2(ui.available_width(), GRAPH_HEIGHT), Sense::hover());
        let outer = resp.rect;
        let plot = Rect::from_min_max(outer.min + vec2(34.0, 10.0), outer.max - vec2(8.0, 24.0));
        let ln_span = (MAX_FREQ / MIN_FREQ).ln();
        let x_of = |f: f32| plot.left() + (f / MIN_FREQ).ln() / ln_span * plot.width();
        let f_of = |x: f32| MIN_FREQ * (MAX_FREQ / MIN_FREQ).powf(((x - plot.left()) / plot.width()).clamp(0.0, 1.0));
        let y_of = |db: f32| plot.center().y - db / SHOWN_DB * plot.height() * 0.5;
        let db_of = |y: f32| ((plot.center().y - y) / (plot.height() * 0.5) * SHOWN_DB).clamp(-MAX_GAIN_DB, MAX_GAIN_DB);

        let enabled = self.cfg.eq.enabled;
        let sr = self.eq_shared.sample_rate().max(8000.0);
        let tone = if enabled { accent() } else { Color32::from_gray(120) };

        painter.rect_filled(plot.expand(6.0), CornerRadius::same(10), plot_background());
        let clipped = painter.with_clip_rect(plot);

        // grid: a line every 6 dB, the zero line brighter; the round frequencies
        for db in [-12, -6, 0, 6, 12] {
            let y = y_of(db as f32);
            let stroke = if db == 0 { Stroke::new(1.0_f32, with_alpha(TEXT, 60)) } else { Stroke::new(1.0_f32, with_alpha(LINE, 90)) };
            painter.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], stroke);
            let text = if db == 0 { "0".to_string() } else { format!("{db:+}") };
            painter.text(pos2(plot.left() - 10.0, y), Align2::RIGHT_CENTER, text, FontId::proportional(10.5), TEXT_DIM);
        }
        for f in [20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10_000.0, 20_000.0] {
            let x = x_of(f);
            painter.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0_f32, with_alpha(LINE, 60)));
            painter.text(pos2(x, plot.bottom() + 8.0), Align2::CENTER_TOP, freq_label(f), FontId::proportional(10.5), TEXT_DIM);
        }

        // what plays: the spectrum as a soft area that fades towards the bottom (scaled so that even
        // the loudest a song gets stays below the top instead of flattening against it)
        let spectrum = self.eq_shared.spectrum();
        let step = plot.width() / SPEC_BINS as f32;
        let tops: Vec<egui::Pos2> = spectrum
            .iter()
            .enumerate()
            .map(|(i, db)| {
                let frac = ((db - SPECTRUM_FLOOR_DB) / (SPECTRUM_TOP_DB - SPECTRUM_FLOOR_DB)).clamp(0.0, 1.0);
                pos2(plot.left() + (i as f32 + 0.5) * step, plot.bottom() - frac * plot.height() * 0.85)
            })
            .collect();
        clipped.add(area(&tops, plot.bottom(), with_alpha(TEXT, 22), with_alpha(TEXT, 0)));

        // the response, filled towards the zero line
        let curve = self.cfg.eq.curve(sr, CURVE_POINTS);
        let points: Vec<egui::Pos2> = curve
            .iter()
            .enumerate()
            .map(|(i, db)| pos2(x_of(curve_freq(i, CURVE_POINTS)), y_of(db.clamp(-SHOWN_DB - 2.0, SHOWN_DB + 2.0))))
            .collect();
        clipped.add(area(&points, y_of(0.0), with_alpha(tone, 70), with_alpha(tone, 6)));
        // the chosen band on its own
        let selected = self.eq_selected.min(NUM_BANDS - 1);
        let sel_band = self.cfg.eq.bands[selected];
        if enabled && sel_band.enabled && sel_band.kind.has_gain() {
            let own: Vec<_> = sel_band
                .curve(sr, CURVE_POINTS)
                .iter()
                .enumerate()
                .map(|(i, db)| pos2(x_of(curve_freq(i, CURVE_POINTS)), y_of(*db)))
                .collect();
            clipped.add(Shape::dashed_line(&own, Stroke::new(1.2_f32, with_alpha(band_color(selected), 170)), 5.0, 4.0));
        }
        clipped.add(Shape::line(points.clone(), Stroke::new(6.0_f32, with_alpha(tone, 40))));
        clipped.add(Shape::line(points, Stroke::new(2.2_f32, tone)));

        // band points (interact first, paint afterwards)
        let mut take_scroll = true;
        let mut hovered_info: Option<(usize, Response)> = None;
        for i in 0..NUM_BANDS {
            let band = self.cfg.eq.bands[i];
            let gain = if band.kind.has_gain() { band.gain_db } else { 0.0 };
            let pos = pos2(x_of(band.freq), y_of(gain));
            let node = ui.interact(Rect::from_center_size(pos, vec2(26.0, 26.0)), ui.id().with(("eq_node", i)), Sense::click_and_drag());
            if node.hovered() || node.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            if node.clicked() || node.drag_started() {
                self.eq_selected = i;
            }
            if node.dragged() {
                if let Some(p) = node.interact_pointer_pos() {
                    let b = &mut self.cfg.eq.bands[i];
                    b.freq = f_of(p.x);
                    if b.kind.has_gain() {
                        b.gain_db = (db_of(p.y) * 10.0).round() / 10.0;
                    }
                    changed = true;
                }
            }
            if node.double_clicked() {
                self.cfg.eq.bands[i].gain_db = 0.0;
                changed = true;
            }
            if node.secondary_clicked() {
                let b = &mut self.cfg.eq.bands[i];
                b.enabled = !b.enabled;
                changed = true;
            }
            if node.hovered() && take_scroll {
                let scroll = ui.input_mut(|inp| std::mem::take(&mut inp.smooth_scroll_delta.y));
                if scroll != 0.0 {
                    let b = &mut self.cfg.eq.bands[i];
                    b.q = (b.q * (1.0 + scroll * 0.004)).clamp(MIN_Q, MAX_Q);
                    self.eq_selected = i;
                    changed = true;
                    take_scroll = false;
                }
                hovered_info = Some((i, node.clone()));
            }
        }
        for (i, &band) in self.cfg.eq.bands.iter().enumerate() {
            let gain = if band.kind.has_gain() { band.gain_db } else { 0.0 };
            let pos = pos2(x_of(band.freq), y_of(gain));
            let color = if band.enabled && enabled { band_color(i) } else { Color32::from_gray(95) };
            let is_sel = i == selected;
            let radius = if is_sel { 10.0 } else { 8.0 };
            if is_sel {
                painter.circle_filled(pos, radius + 5.0, with_alpha(color, 50));
            }
            painter.circle_filled(pos, radius, color);
            painter.circle_stroke(pos, radius, Stroke::new(if is_sel { 2.0_f32 } else { 1.5_f32 }, if is_sel { TEXT } else { BG }));
            painter.text(pos, Align2::CENTER_CENTER, format!("{}", i + 1), FontId::proportional(if is_sel { 11.0 } else { 10.0 }), BG);
        }
        if let Some((i, node)) = hovered_info {
            let b = self.cfg.eq.bands[i];
            node.on_hover_ui(|ui| {
                ui.label(RichText::new(format!("Band {} · {}", i + 1, b.kind.label())).strong());
                ui.label(format!("{} Hz   {} dB   Q {:.2}", freq_label(b.freq), db_label(b.gain_db), b.q));
            });
        }
        if !enabled {
            painter.text(plot.center(), Align2::CENTER_CENTER, "Equalizer is off", FontId::proportional(15.0), TEXT_DIM);
        }
        changed
    }

    // ----------------------------------------------------------- band editor

    /// The chosen band: its kind and its numbers.
    fn eq_band_editor(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        let i = self.eq_selected.min(NUM_BANDS - 1);
        let color = band_color(i);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let (dot, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 12.0, color);
            ui.painter().text(dot.center(), Align2::CENTER_CENTER, format!("{}", i + 1), FontId::proportional(12.0), BG);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(RichText::new(format!("Band {}", i + 1)).size(15.0).strong());
                ui.label(RichText::new("Click a point or a fader to choose a band").size(11.5).color(TEXT_DIM));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let band = &mut self.cfg.eq.bands[i];
                changed |= crate::ui::switch(ui, &mut band.enabled).changed();
                ui.label(RichText::new("Active").size(13.0).color(TEXT_DIM));
            });
        });
        ui.add_space(10.0);
        let band: &mut Band = &mut self.cfg.eq.bands[i];
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 22.0;
            field(ui, "Type", |ui| {
                egui::ComboBox::from_id_salt("eq_kind").selected_text(band.kind.label()).width(120.0).show_ui(ui, |ui| {
                    crate::ui::green_selection(ui);
                    for kind in FilterKind::ALL {
                        if ui.selectable_value(&mut band.kind, kind, kind.label()).changed() {
                            changed = true;
                            if matches!(kind, FilterKind::LowCut | FilterKind::HighCut) {
                                band.q = 0.71;
                            }
                        }
                    }
                });
            });
            field(ui, "Frequency", |ui| {
                let speed = (band.freq * 0.01).max(0.2);
                changed |= ui.add(egui::DragValue::new(&mut band.freq).range(MIN_FREQ..=MAX_FREQ).speed(speed).max_decimals(0).suffix(" Hz")).changed();
            });
            field(ui, "Gain", |ui| {
                let has_gain = band.kind.has_gain();
                changed |= ui
                    .add_enabled(has_gain, egui::DragValue::new(&mut band.gain_db).range(-MAX_GAIN_DB..=MAX_GAIN_DB).speed(0.05).fixed_decimals(1).suffix(" dB"))
                    .changed();
            });
            field(ui, "Width (Q)", |ui| {
                changed |= ui.add(egui::DragValue::new(&mut band.q).range(MIN_Q..=MAX_Q).speed(0.01).fixed_decimals(2)).changed();
            });
        });
        changed
    }

    // ----------------------------------------------------------------- faders

    fn eq_faders(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        let enabled = self.cfg.eq.enabled;
        let columns = NUM_BANDS + 2;
        let col_w = ((ui.available_width() / columns as f32).floor()).max(44.0);
        let total_h = FADER_HEIGHT + 52.0;

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;

            // preamp
            ui.allocate_ui_with_layout(vec2(col_w, total_h), Layout::top_down(Align::Center), |ui| {
                ui.label(RichText::new(db_label(self.cfg.eq.preamp_db)).monospace().size(12.0));
                changed |= fader(ui, &mut self.cfg.eq.preamp_db, MAX_PREAMP_DB, col_w, TEXT, false, enabled).changed();
                ui.label(RichText::new("Preamp").size(11.5).color(TEXT_DIM));
                if self.cfg.eq.auto_headroom && enabled {
                    let auto = self.cfg.eq.auto_gain_db(self.eq_shared.sample_rate().max(8000.0));
                    ui.label(RichText::new(format!("auto {auto:.1}")).size(10.5).color(TEXT_DIM));
                }
            });

            for i in 0..NUM_BANDS {
                let band = self.cfg.eq.bands[i];
                ui.allocate_ui_with_layout(vec2(col_w, total_h), Layout::top_down(Align::Center), |ui| {
                    let gain_text = if band.kind.has_gain() { db_label(band.gain_db) } else { "—".to_string() };
                    ui.label(RichText::new(gain_text).monospace().size(12.0));
                    let mut gain = band.gain_db;
                    let resp = fader(ui, &mut gain, MAX_GAIN_DB, col_w, band_color(i), i == self.eq_selected, enabled && band.enabled && band.kind.has_gain());
                    if resp.clicked() || resp.drag_started() {
                        self.eq_selected = i;
                    }
                    if resp.changed() {
                        self.cfg.eq.bands[i].gain_db = gain;
                        self.eq_selected = i;
                        changed = true;
                    }
                    let label_color = if i == self.eq_selected { TEXT } else { TEXT_DIM };
                    ui.label(RichText::new(freq_label(band.freq)).size(11.5).color(label_color));
                });
            }

            // output meter
            ui.allocate_ui_with_layout(vec2(col_w, total_h), Layout::top_down(Align::Center), |ui| {
                let peak = if self.playing { self.eq_shared.peak() } else { 0.0 };
                let peak_db = 20.0 * peak.max(1e-5).log10();
                let clip = peak_db > -0.2;
                ui.label(
                    RichText::new(if peak > 1e-4 { format!("{peak_db:.1}") } else { "-∞".to_string() })
                        .monospace()
                        .size(12.0)
                        .color(if clip { DANGER } else { TEXT }),
                );
                meter(ui, peak_db, FADER_HEIGHT);
                ui.label(RichText::new("Output").size(11.5).color(TEXT_DIM));
                let gr = if self.playing && enabled { self.eq_shared.reduction_db() } else { 0.0 };
                ui.label(RichText::new(format!("Limiter {gr:.1}")).size(10.5).color(if gr > 0.1 { WARN } else { TEXT_DIM }));
            });
        });
        divider(ui);
        changed |= switch_row(ui, &mut self.cfg.eq.auto_headroom, "Auto headroom", "Turns everything down by the largest boost, so boosting never clips.");
        changed
    }
}

/// A small dim label with its control below.
fn field(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(RichText::new(label).size(11.5).color(TEXT_DIM));
        add(ui);
    });
}

/// The area between a line through `points` and the height `base`: `edge` at the line, fading
/// to `far` at the base. A mesh, so the line may go up and down as it likes.
fn area(points: &[egui::Pos2], base: f32, edge: Color32, far: Color32) -> Shape {
    let mut mesh = Mesh::default();
    for p in points {
        mesh.colored_vertex(*p, edge);
        mesh.colored_vertex(pos2(p.x, base), far);
    }
    for i in 0..points.len().saturating_sub(1) {
        let (a, b, c, d) = (2 * i as u32, 2 * i as u32 + 1, 2 * i as u32 + 2, 2 * i as u32 + 3);
        mesh.add_triangle(a, b, c);
        mesh.add_triangle(b, d, c);
    }
    Shape::mesh(mesh)
}

/// A vertical gain fader with centre detent, tick marks and a filled throw.
fn fader(
    ui: &mut Ui,
    value: &mut f32,
    range: f32,
    width: f32,
    color: Color32,
    selected: bool,
    active: bool,
) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(width, FADER_HEIGHT), Sense::click_and_drag());
    pointer_on_hover(&resp);
    let top = rect.top() + 10.0;
    let bottom = rect.bottom() - 10.0;
    let y_of = |v: f32| bottom - (v + range) / (2.0 * range) * (bottom - top);

    let mut new = *value;
    if resp.dragged() || resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            let v = (bottom - p.y) / (bottom - top) * 2.0 * range - range;
            new = (v * 10.0).round() / 10.0;
            if new.abs() < 0.4 {
                new = 0.0;
            }
        }
    }
    if resp.double_clicked() {
        new = 0.0;
    }
    if resp.hovered() {
        let scroll = ui.input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta.y));
        if scroll != 0.0 {
            new += scroll * 0.02;
        }
    }
    new = ((new * 10.0).round() / 10.0).clamp(-range, range);
    if (new - *value).abs() > f32::EPSILON {
        *value = new;
        resp.mark_changed();
    }

    let cx = rect.center().x;
    let p = ui.painter();
    let tone = if active { color } else { Color32::from_gray(90) };
    if selected {
        p.rect_filled(rect.shrink2(vec2(2.0, 0.0)), CornerRadius::same(6), with_alpha(color, 16));
    }
    // ticks
    let step = 3.0;
    let mut db = -range;
    while db <= range + 0.01 {
        let y = y_of(db);
        let major = db.abs() < 0.01;
        let len = if major { 9.0 } else { 4.0 };
        p.line_segment(
            [pos2(cx - 8.0 - len, y), pos2(cx - 8.0, y)],
            Stroke::new(1.0_f32, if major { Color32::from_gray(120) } else { LINE }),
        );
        db += step;
    }
    // groove and throw
    p.rect_filled(
        Rect::from_min_max(pos2(cx - 2.0, top), pos2(cx + 2.0, bottom)),
        2.0,
        LINE,
    );
    let (y0, y1) = (y_of(0.0), y_of(*value));
    p.rect_filled(
        Rect::from_min_max(pos2(cx - 2.0, y0.min(y1)), pos2(cx + 2.0, y0.max(y1))),
        2.0,
        tone,
    );
    // knob
    let knob = Rect::from_center_size(pos2(cx, y1), vec2(26.0, 13.0));
    let hot = resp.hovered() || resp.dragged();
    p.rect_filled(
        knob,
        CornerRadius::same(4),
        if hot { Color32::from_gray(238) } else { Color32::from_gray(205) },
    );
    p.line_segment(
        [pos2(knob.left() + 4.0, y1), pos2(knob.right() - 4.0, y1)],
        Stroke::new(2.0_f32, tone),
    );
    resp
}

/// Vertical level meter, -60 … 0 dBFS with green/yellow/red zones.
fn meter(ui: &mut Ui, peak_db: f32, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(16.0, height), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(3), CARD_HOVER);
    let segments = 48;
    let gap = 1.5;
    let seg_h = (rect.height() - gap * (segments as f32 - 1.0)) / segments as f32;
    let level = ((peak_db + 60.0) / 60.0).clamp(0.0, 1.0);
    for s in 0..segments {
        let frac = (s as f32 + 1.0) / segments as f32;
        let y1 = rect.bottom() - s as f32 * (seg_h + gap);
        let seg = Rect::from_min_max(pos2(rect.left() + 2.0, y1 - seg_h), pos2(rect.right() - 2.0, y1));
        let db = frac * 60.0 - 60.0;
        let color = if db > -3.0 {
            DANGER
        } else if db > -12.0 {
            WARN
        } else {
            OK
        };
        let lit = frac <= level;
        p.rect_filled(seg, 1.0, if lit { color } else { with_alpha(color, 22) });
    }
}

//! The parts every settings page is built from, so all of them look and read the same: a page
//! title, sections (a caption over a card) and rows (what a setting is and does on the left, its
//! control on the right, or below it when the control is wide).

use eframe::egui::{self, vec2, Align, CornerRadius, Label, Layout, Margin, RichText, Sense, Stroke, Ui};

use crate::ui::{self, TEXT, TEXT_DIM};

/// Space above and below the line between two rows.
const ROW_GAP: f32 = 12.0;
/// Space between the text of a row and its control.
const TEXT_GAP: f32 = 28.0;

/// The title of a settings page, with a line about what is on it.
pub(super) fn page_header(ui: &mut Ui, title: &str, about: &str) {
    ui.label(RichText::new(title).size(25.0).strong().color(TEXT));
    if !about.is_empty() {
        ui.add_space(3.0);
        ui.add(Label::new(RichText::new(about).size(13.0).color(TEXT_DIM)).wrap());
    }
    ui.add_space(18.0);
}

/// A group of settings: a small caption, then a card that holds its rows.
pub(super) fn section<R>(ui: &mut Ui, caption: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    if !caption.is_empty() {
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(RichText::new(caption.to_uppercase()).size(11.5).strong().color(TEXT_DIM));
        });
    }
    let inner = egui::Frame::new()
        .fill(ui::CARD)
        .stroke(Stroke::new(1.0_f32, ui::EDGE))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::symmetric(18, 16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
            add(ui)
        })
        .inner;
    ui.add_space(22.0);
    inner
}

/// The line between two rows of a section.
pub(super) fn divider(ui: &mut Ui) {
    ui.add_space(ROW_GAP - 4.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, ui::with_alpha(TEXT, 16));
    ui.add_space(ROW_GAP);
}

/// What a setting is (and, dimmer, what it does), as wide as `width`.
fn describe(ui: &mut Ui, width: f32, title: &str, help: &str) -> egui::Rect {
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.add(Label::new(RichText::new(title).size(14.5).color(TEXT)).wrap());
        if !help.is_empty() {
            ui.add(Label::new(RichText::new(help).size(12.5).color(TEXT_DIM)).wrap());
        }
    })
    .response
    .rect
}

/// One setting: its name and what it does on the left, its control on the right.
pub(super) fn row<R>(ui: &mut Ui, title: &str, help: &str, control: impl FnOnce(&mut Ui) -> R) -> R {
    row_with_text(ui, title, help, control).1
}

/// The same, also giving where the text is (a click there can change the setting too).
///
/// The control is laid out first, from the right (so several widgets in it come right to left);
/// the text takes the rest of the width.
fn row_with_text<R>(ui: &mut Ui, title: &str, help: &str, control: impl FnOnce(&mut Ui) -> R) -> (egui::Rect, R) {
    let width = ui.available_width();
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::right_to_left(Align::Min), |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        let inner = control(ui);
        ui.add_space(TEXT_GAP - 8.0);
        let text = describe(ui, ui.available_width().max(160.0), title, help);
        (text, inner)
    })
    .inner
}

/// A setting whose control needs the width (a choice of several, a list): the control goes below.
pub(super) fn row_below<R>(ui: &mut Ui, title: &str, help: &str, control: impl FnOnce(&mut Ui) -> R) -> R {
    describe(ui, ui.available_width(), title, help);
    ui.add_space(10.0);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        control(ui)
    })
    .inner
}

/// A setting that is on or off; a click on its text switches it too. True when it changed.
pub(super) fn switch_row(ui: &mut Ui, value: &mut bool, title: &str, help: &str) -> bool {
    let (text, resp) = row_with_text(ui, title, help, |ui| ui::switch(ui, value));
    let click = ui.interact(text, resp.id.with("text"), Sense::click());
    if ui.is_enabled() && click.clicked() {
        *value = !*value;
        return true;
    }
    resp.changed()
}

/// Help that belongs to the whole section, not one row.
pub(super) fn note(ui: &mut Ui, text: &str) {
    ui.add(Label::new(RichText::new(text).size(12.5).color(TEXT_DIM)).wrap());
}

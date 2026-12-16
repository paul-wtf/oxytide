//! The theme files in the interface: which one is in use, and the picker in
//! *Settings → Appearance → Theme*.

use eframe::egui::{self, RichText};

use super::settings_kit::{divider, row, row_below};
use super::{App, pill, ui, icons, open_url};
use crate::theme_file::{self, CustomTheme};

/// The theme files found in the themes folder, and the ones that could not be read.
pub struct Themes {
    pub list: Vec<CustomTheme>,
    pub problems: Vec<(String, String)>,
}

impl Themes {
    pub fn load() -> Self {
        let (list, problems) = theme_file::discover(&theme_file::themes_dir());
        Self { list, problems }
    }
}

impl App {
    /// The theme file in use, if one is chosen and still exists.
    pub(super) fn custom_theme(&self) -> Option<&CustomTheme> {
        if self.cfg.theme.is_empty() {
            return None;
        }
        self.themes.list.iter().find(|t| t.id == self.cfg.theme)
    }

    /// The rows of *Settings → Appearance → Theme*.
    pub(super) fn theme_settings(&mut self, ui: &mut egui::Ui) {
        let mut choose: Option<String> = None;
        row_below(
            ui,
            "Theme",
            "Colours for the whole app. The built-in look follows the cover; a theme file sets its own colours (see API.md to make one).",
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    if pill(ui, "Built-in", self.cfg.theme.is_empty(), 90.0).clicked() {
                        choose = Some(String::new());
                    }
                    for t in &self.themes.list {
                        let label = &t.name;
                        let width = 28.0 + label.chars().count() as f32 * 8.0;
                        let about = if t.author.is_empty() { t.description.clone() } else { format!("{} (by {})", t.description, t.author) };
                        if pill(ui, label, self.cfg.theme == t.id, width).on_hover_text(about).clicked() {
                            choose = Some(t.id.clone());
                        }
                    }
                });
                for (name, why) in &self.themes.problems {
                    ui.label(RichText::new(format!("{name}.toml: {why}")).size(12.0).color(ui::DANGER));
                }
            },
        );
        if let Some(id) = choose {
            self.cfg.theme = id;
            self.touch();
        }
        divider(ui);
        let found = match self.themes.list.len() {
            0 => "No theme files yet.".to_string(),
            1 => "One theme file found.".to_string(),
            n => format!("{n} theme files found."),
        };
        row(ui, "Theme files", &found, |ui| {
            if ui::glass_button(ui, icons::ARROW_CLOCKWISE, "Reload").clicked() {
                self.themes = Themes::load();
            }
            if ui::glass_button(ui, icons::FOLDER_OPEN, "Open folder").clicked() {
                let dir = theme_file::themes_dir();
                let _ = std::fs::create_dir_all(&dir);
                open_url(&dir.to_string_lossy());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_example_themes_are_valid() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples").join("themes");
        let (themes, problems) = crate::theme_file::discover(&dir);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(themes.len() >= 3);
    }
}

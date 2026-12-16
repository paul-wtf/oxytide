//! The theme files in the interface: which one is in use, and the picker in
//! *Settings → Appearance → Theme*.

use eframe::egui::{self, RichText};

use super::{App, settings_group, TEXT_DIM, pill, ui, icons, open_url};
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

    pub(super) fn theme_settings(&mut self, ui: &mut egui::Ui) {
        settings_group(ui, "Theme");
        ui.label(RichText::new("Colours for the whole app. The built-in look follows the cover; a theme file sets its own colours (see API.md to make one).").size(12.5).color(TEXT_DIM));
        ui.add_space(6.0);
        let mut choose: Option<String> = None;
        ui.horizontal_wrapped(|ui| {
            if pill(ui, "Built-in", self.cfg.theme.is_empty(), 90.0).clicked() {
                choose = Some(String::new());
            }
            for t in &self.themes.list {
                let label = &t.name;
                let width = 28.0 + label.chars().count() as f32 * 8.0;
                if pill(ui, label, self.cfg.theme == t.id, width).on_hover_text(if t.author.is_empty() { t.description.clone() } else { format!("{} (by {})", t.description, t.author) }).clicked() {
                    choose = Some(t.id.clone());
                }
            }
        });
        if let Some(id) = choose {
            self.cfg.theme = id;
            self.touch();
        }
        if self.themes.list.is_empty() {
            ui.label(RichText::new("No theme files yet.").size(12.5).color(TEXT_DIM));
        }
        for (name, why) in &self.themes.problems {
            ui.label(RichText::new(format!("{name}.toml: {why}")).size(12.0).color(ui::DANGER));
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui::glass_button(ui, icons::FOLDER_OPEN, "Open themes folder").clicked() {
                let dir = theme_file::themes_dir();
                let _ = std::fs::create_dir_all(&dir);
                open_url(&dir.to_string_lossy());
            }
            if ui::glass_button(ui, icons::ARROW_CLOCKWISE, "Reload").clicked() {
                self.themes = Themes::load();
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

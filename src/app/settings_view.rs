//! The settings window: a sidebar of pages in three groups, and the page.
//!
//! Every page is made of the same parts (see `settings_kit`): sections with a caption, and in
//! them rows that say what a setting is and does, with its control on the right or below.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use eframe::egui::{self, vec2, Align, Layout, RichText, Ui};

use super::settings_kit::{divider, note, page_header, row, row_below, section, switch_row};
use super::{ellipsize, human_bytes, open_url, App, SettingsTab, UpdateStatus, LINE, TEXT_DIM};
use crate::audio::AudioCmd;
use crate::config::StreamQuality;
use crate::discord::DiscordCmd;
use crate::net::Cmd;
use crate::transition::TransitionMode;
use crate::ui::{self, action_button, icons, nav_item, pill};
use crate::update;

/// The width of the sidebar.
const SIDEBAR_W: f32 = 214.0;
/// Sliders on the right of a row.
const SLIDER_W: f32 = 200.0;

/// A page in the sidebar: which, its icon and its name.
type Page = (SettingsTab, &'static str, &'static str);

/// The pages, in groups: (caption, pages).
const PAGES: [(&str, &[Page]); 3] = [
    (
        "Listening",
        &[
            (SettingsTab::Playback, icons::PLAY_CIRCLE, "Playback"),
            (SettingsTab::Equalizer, icons::SLIDERS, "Equalizer"),
            (SettingsTab::Downloads, icons::DOWNLOAD_SIMPLE, "Downloads"),
        ],
    ),
    (
        "Sharing",
        &[
            (SettingsTab::Discord, icons::DISCORD_LOGO, "Discord"),
            (SettingsTab::Scrobbling, icons::VINYL_RECORD, "Scrobbling"),
            (SettingsTab::Overlay, icons::BROADCAST, "Overlay & API"),
            (SettingsTab::Jam, icons::USERS_THREE, "Jam"),
        ],
    ),
    (
        "App",
        &[
            (SettingsTab::Appearance, icons::PALETTE, "Appearance"),
            (SettingsTab::System, icons::DESKTOP, "System"),
            (SettingsTab::Shortcuts, icons::KEYBOARD, "Shortcuts"),
            (SettingsTab::Account, icons::USER_CIRCLE, "Account"),
        ],
    ),
];

const QUALITIES: [(StreamQuality, &str); 3] =
    [(StreamQuality::Lossless, "Lossless"), (StreamQuality::High, "High"), (StreamQuality::Low, "Data saver")];

impl App {
    pub(super) fn settings_modal(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let frame = egui::Frame::new()
            .fill(ui::panel_solid())
            .stroke(egui::Stroke::new(1.0_f32, ui::EDGE))
            .corner_radius(egui::CornerRadius::same(18))
            .inner_margin(egui::Margin::same(0));
        let modal = egui::Modal::new(egui::Id::new("settings_modal")).frame(frame).show(ctx, |ui| {
            let screen = ctx.screen_rect().size();
            let modal_w = (screen.x - 120.0).clamp(760.0, 1120.0);
            let modal_h = (screen.y - 140.0).clamp(440.0, 780.0);
            ui.set_width(modal_w);
            ui.set_height(modal_h);
            ui.spacing_mut().item_spacing = vec2(0.0, 4.0);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(SIDEBAR_W, modal_h), Layout::top_down(Align::Min), |ui| self.settings_sidebar(ui));
                let sep = ui.max_rect();
                ui.painter().line_segment(
                    [egui::pos2(sep.left() + SIDEBAR_W, sep.top()), egui::pos2(sep.left() + SIDEBAR_W, sep.top() + modal_h)],
                    egui::Stroke::new(1.0_f32, LINE),
                );
                ui.allocate_ui_with_layout(vec2(modal_w - SIDEBAR_W - 1.0, modal_h), Layout::top_down(Align::Min), |ui| {
                    egui::Frame::new().inner_margin(egui::Margin::symmetric(30, 24)).show(ui, |ui| {
                        ui.set_width(modal_w - SIDEBAR_W - 1.0 - 60.0);
                        ui.set_height(modal_h - 48.0);
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        egui::ScrollArea::vertical()
                            .id_salt(("settings_scroll", self.settings_tab as u8))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                // room for the scroll bar
                                ui.set_width(ui.available_width() - 10.0);
                                self.settings_page(ui);
                            });
                    });
                });
            });
        });
        if modal.should_close() {
            self.settings_open = false;
        }
    }

    fn settings_sidebar(&mut self, ui: &mut Ui) {
        ui.add_space(22.0);
        ui.horizontal(|ui| {
            ui.add_space(22.0);
            ui.label(RichText::new("Settings").strong().size(19.0));
        });
        ui.add_space(14.0);
        egui::Frame::new().inner_margin(egui::Margin::symmetric(12, 0)).show(ui, |ui| {
            for (caption, pages) in PAGES {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.label(RichText::new(caption.to_uppercase()).size(10.5).strong().color(TEXT_DIM));
                });
                ui.add_space(2.0);
                for (tab, icon, label) in pages {
                    if nav_item(ui, icon, label, self.settings_tab == *tab, None).clicked() {
                        self.settings_tab = *tab;
                    }
                }
            }
        });
    }

    fn settings_page(&mut self, ui: &mut Ui) {
        match self.settings_tab {
            SettingsTab::Playback => self.playback_page(ui),
            SettingsTab::Equalizer => self.equalizer_view(ui),
            SettingsTab::Downloads => self.downloads_page(ui),
            SettingsTab::Appearance => self.appearance_page(ui),
            SettingsTab::Discord => self.discord_page(ui),
            SettingsTab::Jam => self.jam_page(ui),
            SettingsTab::Overlay => self.overlay_page(ui),
            SettingsTab::System => self.system_page(ui),
            SettingsTab::Shortcuts => shortcuts_page(ui),
            SettingsTab::Account => self.account_page(ui),
            SettingsTab::Scrobbling => self.scrobbling_page(ui),
        }
    }

    // ------------------------------------------------------------------ playback

    fn playback_page(&mut self, ui: &mut Ui) {
        page_header(ui, "Playback", "How songs sound and how one follows the other.");

        section(ui, "Sound", |ui| {
            let help = match self.cfg.stream_quality {
                StreamQuality::Lossless => "The best quality TIDAL has for each song (FLAC, CD quality or better). About 40 MB per song.",
                StreamQuality::High => "AAC at 320 kbit/s: sounds nearly the same and needs about a quarter of the data.",
                StreamQuality::Low => "AAC at 96 kbit/s, for slow or metered connections.",
            };
            let chosen = QUALITIES.iter().position(|(q, _)| *q == self.cfg.stream_quality).unwrap_or(0);
            let picked = row_below(ui, "Streaming quality", help, |ui| {
                ui::segmented(ui, egui::Id::new("stream_quality"), &QUALITIES.map(|(_, l)| l), chosen)
            });
            if let Some(i) = picked.filter(|i| *i != chosen) {
                self.cfg.stream_quality = QUALITIES[i].0;
                self.net.send(Cmd::SetQuality(self.cfg.stream_quality.api().to_string()));
                self.touch();
            }
            divider(ui);
            let mut v = self.cfg.normalize;
            if switch_row(ui, &mut v, "Normalize volume",
                "Songs play at about the same loudness (from TIDAL's loudness data), so a quiet one does not have to be turned up and the next loud one does not startle.") {
                self.cfg.normalize = v;
                self.audio.send(AudioCmd::SetNormalize(self.cfg.normalize()));
                self.touch();
            }
            if self.cfg.normalize {
                divider(ui);
                let help = if self.cfg.normalize_album {
                    "Albums play at about the same loudness; within one, a quiet song stays quiet, as on the record. Songs without album data are evened out on their own."
                } else {
                    "Every song plays at about the same loudness, also within an album."
                };
                let chosen = usize::from(self.cfg.normalize_album);
                let picked = row_below(ui, "Even out", help, |ui| ui::segmented(ui, egui::Id::new("normalize_by"), &["Each song", "Each album"], chosen));
                if let Some(i) = picked.filter(|i| *i != chosen) {
                    self.cfg.normalize_album = i == 1;
                    self.audio.send(AudioCmd::SetNormalize(self.cfg.normalize()));
                    self.touch();
                }
            }
            divider(ui);
            self.output_device_row(ui);
        });

        section(ui, "Signal path", |ui| self.signal_path(ui));

        section(ui, "Between songs", |ui| {
            let before = (self.cfg.transition, self.cfg.crossfade_secs);
            let modes = [(TransitionMode::Off, "Gapless"), (TransitionMode::Crossfade, "Crossfade")];
            let chosen = modes.iter().position(|(m, _)| *m == self.cfg.transition).unwrap_or(0);
            let help = match self.cfg.transition {
                TransitionMode::Off => "The next song starts without a pause as soon as the current one ends.",
                TransitionMode::Crossfade => "The last seconds of a song fade into the next one.",
            };
            if let Some(i) = row_below(ui, "Transition", help, |ui| ui::segmented(ui, egui::Id::new("transition"), &modes.map(|(_, l)| l), chosen)) {
                self.cfg.transition = modes[i].0;
            }
            if self.cfg.transition != TransitionMode::Off {
                divider(ui);
                row(ui, "Crossfade length", "How long the two songs overlap.", |ui| {
                    ui.spacing_mut().slider_width = SLIDER_W;
                    ui.add(egui::Slider::new(&mut self.cfg.crossfade_secs, 0.5..=15.0).suffix(" s").fixed_decimals(1).clamping(egui::SliderClamping::Never));
                });
                self.cfg.crossfade_secs = self.cfg.crossfade_secs.clamp(0.1, 30.0);
            }
            if before != (self.cfg.transition, self.cfg.crossfade_secs) {
                // in a jam songs follow each other without a gap: the setting counts afterwards
                if !self.in_jam() {
                    self.audio.send(AudioCmd::SetTransition(self.cfg.transition()));
                }
                self.touch();
            }
            divider(ui);
            let mut on = self.cfg.autoplay_radio;
            if switch_row(ui, &mut on, "Autoplay", "When the queue runs out, similar songs keep playing (TIDAL's radio of the last song). Not while repeat is on.") {
                self.cfg.autoplay_radio = on;
                self.touch();
            }
        });
    }

    /// What happens to the song that plays on its way to the sound server.
    fn signal_path(&self, ui: &mut Ui) {
        let Some(signal) = &self.now_signal else {
            note(ui, "Play a song to see what reaches the sound server, and whether Oxytide changes it.");
            return;
        };
        let codec = match signal.codec.as_deref() {
            Some(c) if c.starts_with("FLAC") => Some("FLAC"),
            Some(c) if c.starts_with("MP4A") || c.starts_with("AAC") => Some("AAC"),
            Some(c) if c.starts_with("ALAC") => Some("ALAC"),
            _ => None,
        };
        let channels = match signal.channels {
            1 => "mono".to_string(),
            2 => "stereo".to_string(),
            n => format!("{n} channels (as stereo)"),
        };
        let source = [codec.map(str::to_string), signal.bits.map(|b| format!("{b} bit")), Some(khz(signal.rate)), Some(channels)];
        row(ui, "This song", &source.into_iter().flatten().collect::<Vec<_>>().join(" · "), |_| {});
        divider(ui);
        let sample = match signal.out_format.as_str() {
            "f32" => "32-bit float",
            "f64" => "64-bit float",
            "i32" | "u32" => "32 bit",
            "i24" | "u24" => "24 bit",
            "i16" | "u16" => "16 bit",
            other => other,
        };
        row(ui, "To the sound server", &format!("{} · {sample}", khz(signal.out_rate)), |_| {});
        divider(ui);

        let mut changes = Vec::new();
        if signal.out_rate != signal.rate {
            changes.push(format!("converted from {} to {}", khz(signal.rate), khz(signal.out_rate)));
        }
        if self.cfg.volume < 0.995 {
            changes.push(format!("volume {:.0} %", self.cfg.volume.max(0.0) * 100.0));
        }
        let level = signal.loudness.map_or(1.0, |l| l.factor(self.cfg.normalize()));
        if (level - 1.0).abs() > 0.001 {
            changes.push(format!("loudness {:+.1} dB", 20.0 * level.log10()));
        }
        if self.cfg.eq.enabled {
            changes.push("equalizer".to_string());
        }
        if self.winamp.is_some() && self.cfg.winamp.balance != 0.0 {
            changes.push("balance".to_string());
        }
        if sample == "16 bit" && signal.bits.is_some_and(|b| b > 16) {
            changes.push("cut to 16 bit".to_string());
        }
        let crossfade = self.cfg.transition != TransitionMode::Off;
        let (title, text) = if changes.is_empty() {
            let note = if crossfade { " (except where songs crossfade)" } else { "" };
            ("Bit-perfect", format!("Oxytide hands the song on unchanged{note}."))
        } else {
            ("Changed by Oxytide", format!("{}.", capitalise(&changes.join(", "))))
        };
        row(ui, title, &text, |_| {});
        if signal.out_rate != signal.rate {
            ui.add_space(10.0);
            if cfg!(target_os = "linux") {
                note(ui, &format!(
                    "The sound server runs at {}. PipeWire takes a song at its own rate when that rate is listed in default.clock.allowed-rates; Oxytide then plays it unconverted.",
                    khz(signal.out_rate)
                ));
            } else if cfg!(target_os = "macos") {
                note(ui, &format!("macOS mixes at {}. The device's format in Audio MIDI Setup sets that rate.", khz(signal.out_rate)));
            } else {
                note(ui, &format!("Windows mixes at {}. The device's format in the Windows sound settings sets that rate.", khz(signal.out_rate)));
            }
        }
    }

    fn output_device_row(&mut self, ui: &mut Ui) {
        let devices = self.devices.clone();
        let selected = if self.cfg.output_device.is_empty() {
            "Default device".to_string()
        } else {
            devices.iter().find(|d| d.id == self.cfg.output_device).map_or_else(|| self.cfg.output_device.clone(), |d| d.label.clone())
        };
        let mut picked: Option<String> = None;
        row_below(ui, "Output device", "Where the sound comes out. The default follows the system.", |ui| {
            egui::ComboBox::from_id_salt("settings_device").selected_text(ellipsize(&selected, 54)).width(ui.available_width().min(440.0)).show_ui(ui, |ui| {
                ui::green_selection(ui);
                if ui.selectable_label(self.cfg.output_device.is_empty(), "Default device").clicked() {
                    picked = Some(String::new());
                }
                for device in &devices {
                    if ui.selectable_label(self.cfg.output_device == device.id, &device.label).clicked() {
                        picked = Some(device.id.clone());
                    }
                }
            });
        });
        if let Some(device) = picked {
            self.cfg.output_device.clone_from(&device);
            self.audio.send(AudioCmd::SetDevice(device));
            self.touch();
        }
    }

    // ----------------------------------------------------------------- downloads

    fn downloads_page(&mut self, ui: &mut Ui) {
        page_header(
            ui,
            "Downloads",
            "Downloaded albums, playlists and songs play without a connection. They are encrypted for this computer and your account; \
             without signing in for 30 days they do not play until you are online again.",
        );

        let used = self.downloads.used();
        let limit = self.cfg.download_limit_gb;
        let waiting = self.downloads.pending();
        section(ui, "Space", |ui| {
            let state = if self.downloads.locked() && self.downloads.signed_in() {
                "Paused until TIDAL confirms the account".to_string()
            } else if self.cfg.downloads_paused {
                "Paused".to_string()
            } else if self.downloads.no_space {
                "Stopped: not enough space".to_string()
            } else if waiting > 0 {
                format!("{waiting} songs to go")
            } else {
                "Everything is downloaded".to_string()
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(human_bytes(used)).size(22.0).strong());
                let of = if limit > 0.0 { format!("used of {limit:.0} GB") } else { "used".to_string() };
                ui.label(RichText::new(of).size(13.5).color(TEXT_DIM));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(state).size(13.0).color(TEXT_DIM));
                });
            });
            if limit > 0.0 {
                ui.add_space(4.0);
                let share = (used as f64 / (f64::from(limit) * 1e9)).clamp(0.0, 1.0) as f32;
                usage_bar(ui, share);
            }
            divider(ui);
            let mut changed = false;
            row(ui, "Use at most", "Downloads stop when they take this much space.", |ui| {
                ui.spacing_mut().slider_width = SLIDER_W;
                changed |= ui
                    .add(
                        egui::Slider::new(&mut self.cfg.download_limit_gb, 0.0..=1000.0)
                            .logarithmic(true)
                            .integer()
                            .custom_formatter(|v, _| if v < 0.5 { "no limit".into() } else { format!("{v:.0} GB") })
                            .custom_parser(|t| t.trim().trim_end_matches("GB").trim().parse().ok().or_else(|| t.contains("no").then_some(0.0))),
                    )
                    .changed();
            });
            divider(ui);
            row(ui, "Always leave free", "Space on the disk that downloads never take.", |ui| {
                ui.spacing_mut().slider_width = SLIDER_W;
                changed |= ui.add(egui::Slider::new(&mut self.cfg.download_min_free_gb, 0.0..=100.0).integer().suffix(" GB")).changed();
            });
            if changed {
                self.downloads.set_limits(self.cfg.download_limit_gb, self.cfg.download_min_free_gb);
                self.touch();
            }
        });

        section(ui, "Quality and folder", |ui| {
            let chosen = QUALITIES.iter().position(|(q, _)| *q == self.cfg.download_quality).unwrap_or(0);
            if let Some(i) = row_below(ui, "Download quality", "Songs already downloaded keep their quality.", |ui| {
                ui::segmented(ui, egui::Id::new("download_quality"), &QUALITIES.map(|(_, l)| l), chosen)
            }) {
                if i != chosen {
                    self.cfg.download_quality = QUALITIES[i].0;
                    self.downloads.quality = self.cfg.download_quality.api().to_string();
                    self.touch();
                }
            }
            divider(ui);
            let dir = self.downloads.dir().display().to_string();
            let change = row(ui, "Folder", &dir, |ui| action_button(ui, icons::FOLDER_OPEN, "Change…", false).clicked());
            if change && self.download_pick.is_none() {
                self.pick_download_folder(ui.ctx());
            }
        });
        self.take_download_folder();

        section(ui, "Manage", |ui| {
            let mut paused = self.cfg.downloads_paused;
            if switch_row(ui, &mut paused, "Pause downloads", "Songs wait until this is switched off; what is downloaded so far is kept.") {
                self.cfg.downloads_paused = paused;
                self.downloads.paused = paused;
                if paused {
                    self.downloads.stop_all();
                }
                self.touch();
            }
            divider(ui);
            let label = if self.confirm_clear_downloads { "Click again to delete" } else { "Delete all" };
            if row(ui, "Delete all downloads", "Removes every downloaded song from this computer.", |ui| action_button(ui, icons::TRASH, label, false).clicked()) {
                if self.confirm_clear_downloads {
                    self.downloads.clear();
                    self.confirm_clear_downloads = false;
                    self.toast("All downloads deleted".into());
                } else {
                    self.confirm_clear_downloads = true;
                }
            }
        });
        if waiting > 0 {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
    }

    /// Ask for a folder for the downloads (the dialog runs on a thread of its own).
    fn pick_download_folder(&mut self, ctx: &egui::Context) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.download_pick = Some(rx);
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new().name("oxytide-pick".into()).spawn(move || {
            // the Linux portal dialog needs a Tokio runtime
            let picked = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .and_then(|rt| rt.block_on(rfd::AsyncFileDialog::new().set_title("Folder for downloads").pick_folder()));
            if let Some(dir) = picked {
                let _ = tx.send(dir.path().to_path_buf());
            }
            ctx.request_repaint();
        });
        if spawned.is_err() {
            self.download_pick = None;
        }
    }

    /// The folder picked for the downloads, once there is one: move them there.
    fn take_download_folder(&mut self) {
        let Some(dir) = self.download_pick.as_ref().and_then(|rx| rx.try_recv().ok()) else { return };
        self.download_pick = None;
        let dir = dir.join("oxytide-downloads");
        match self.downloads.move_to(dir.clone()) {
            Ok(()) => {
                self.cfg.download_dir = dir.display().to_string();
                self.touch();
                self.toast("Downloads moved".into());
            }
            Err(e) => self.toast(format!("Could not move the downloads: {e}")),
        }
    }

    // ---------------------------------------------------------------- appearance

    fn appearance_page(&mut self, ui: &mut Ui) {
        page_header(ui, "Appearance", "Colours, covers and lyrics.");
        section(ui, "Theme", |ui| self.theme_settings(ui));

        section(ui, "Size", |ui| {
            const SCALES: [(f32, &str); 6] = [(0.8, "80 %"), (0.9, "90 %"), (1.0, "100 %"), (1.1, "110 %"), (1.25, "125 %"), (1.5, "150 %")];
            let chosen = SCALES
                .iter()
                .enumerate()
                .min_by(|a, b| (a.1 .0 - self.cfg.ui_scale).abs().total_cmp(&(b.1 .0 - self.cfg.ui_scale).abs()))
                .map_or(2, |(i, _)| i);
            let picked = row_below(ui, "Interface size", "Ctrl + Plus, Ctrl + Minus and Ctrl + 0 change it too.", |ui| {
                ui::segmented(ui, egui::Id::new("ui_scale"), &SCALES.map(|(_, l)| l), chosen)
            });
            if let Some(i) = picked.filter(|i| (SCALES[*i].0 - self.cfg.ui_scale).abs() > 0.001) {
                // the next frame takes it over and saves it
                ui.ctx().set_zoom_factor(SCALES[i].0);
            }
        });

        section(ui, "Mouse wheel", |ui| {
            const SPEEDS: [(f32, &str); 4] = [(1.0, "Slow"), (2.0, "Normal"), (3.0, "Fast"), (4.0, "Very fast")];
            let chosen = SPEEDS
                .iter()
                .enumerate()
                .min_by(|a, b| (a.1 .0 - self.cfg.scroll_speed).abs().total_cmp(&(b.1 .0 - self.cfg.scroll_speed).abs()))
                .map_or(1, |(i, _)| i);
            let picked = row_below(ui, "Scroll speed", "How far one notch of the wheel scrolls. Touchpads are not affected.", |ui| {
                ui::segmented(ui, egui::Id::new("scroll_speed"), &SPEEDS.map(|(_, l)| l), chosen)
            });
            if let Some(i) = picked.filter(|i| (SPEEDS[*i].0 - self.cfg.scroll_speed).abs() > 0.001) {
                self.cfg.scroll_speed = SPEEDS[i].0;
                let step = crate::config::wheel_step(self.cfg.scroll_speed);
                ui.ctx().options_mut(|o| o.line_scroll_speed = step);
                self.touch();
            }
        });

        section(ui, "WinAMP", |ui| {
            let switch = row(ui, "WinAMP look", "Main window, equalizer and playlist as in WinAMP 2, with classic skins (.wsz). Right-click it for its menu; Eject or \u{201c}Oxytide view\u{201d} comes back here.", |ui| {
                action_button(ui, icons::LIGHTNING, "Switch", true)
            });
            if switch.clicked() {
                let ctx = ui.ctx().clone();
                self.enter_winamp(&ctx);
            }
        });

        section(ui, "Colours", |ui| {
            let mut v = self.cfg.theme_from_cover;
            if switch_row(ui, &mut v, "Match the interface to the cover",
                "Accent colour, panels and menus take the colours of the playing cover. Grey, very dark or very bright covers fall back to the default look.") {
                self.cfg.theme_from_cover = v;
                self.touch();
            }
            divider(ui);
            let mut v = self.cfg.cover_backdrop;
            if switch_row(ui, &mut v, "Cover backdrop", "The blurred cover and its colours behind the app. Off: a calm, fixed backdrop.") {
                self.cfg.cover_backdrop = v;
                self.touch();
            }
            divider(ui);
            let mut v = self.cfg.fluid_backdrop;
            if switch_row(ui, &mut v, "Fluid gradient", "Slowly drifting colour fields from the cover instead of the blurred picture.") {
                self.cfg.fluid_backdrop = v;
                self.touch();
            }
        });

        section(ui, "Cover", |ui| {
            let mut v = self.cfg.animated_covers;
            if switch_row(ui, &mut v, "Animated covers", "Some albums have a looping video. It plays in the full-screen player and moves the backdrop along.") {
                self.cfg.animated_covers = v;
                self.touch();
            }
            divider(ui);
            let mut v = self.cfg.cover_reflection;
            if switch_row(ui, &mut v, "Reflection", "A soft mirror image below the cover in the full-screen player.") {
                self.cfg.cover_reflection = v;
                self.touch();
            }
            divider(ui);
            let mut v = self.cfg.cover_holo;
            if switch_row(ui, &mut v, "Holo foil", "A rainbow sheen with sparkles that follows the mouse over the cover.") {
                self.cfg.cover_holo = v;
                self.touch();
            }
            divider(ui);
            row_below(ui, "Transition when the song changes", "With a crossfade, the transition takes as long as the crossfade.", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for effect in crate::cover3d::CoverEffect::ALL {
                        let label = effect.label();
                        if pill(ui, label, self.cfg.cover_effect == effect, 28.0 + label.chars().count() as f32 * 8.0).clicked() {
                            self.cfg.cover_effect = effect;
                            self.touch();
                        }
                    }
                });
            });
        });

        section(ui, "Lyrics", |ui| {
            let mut v = self.cfg.lyric_depth;
            if switch_row(ui, &mut v, "Depth blur", "Lines far from the sung one go softly out of focus.") {
                self.cfg.lyric_depth = v;
                self.touch();
            }
            divider(ui);
            row_below(
                ui,
                "Timing",
                "Shifts the lyrics against the music. Lyrics too early? Move to the right (+). Too late? Move to the left (−). Bluetooth speakers usually need +.",
                |ui| {
                    ui.horizontal(|ui| {
                        let mut ms = self.cfg.lyric_offset_ms;
                        ui.spacing_mut().slider_width = 280.0;
                        if ui.add(egui::Slider::new(&mut ms, -1000..=1000).suffix(" ms").step_by(10.0)).changed() {
                            self.cfg.lyric_offset_ms = ms;
                            self.touch();
                        }
                        ui.add_space(8.0);
                        if ui::glass_button(ui, "", "Reset").clicked() && self.cfg.lyric_offset_ms != 0 {
                            self.cfg.lyric_offset_ms = 0;
                            self.touch();
                        }
                    });
                },
            );
        });
    }

    // ------------------------------------------------------------------- discord

    fn scrobbling_page(&mut self, ui: &mut Ui) {
        use crate::scrobble::{ScrobbleCmd, Service};
        page_header(ui, "Scrobbling", "Keep a record of what you listen to on Last.fm or ListenBrainz. Nothing is sent until you connect an account, and Oxytide keeps no history of its own.");
        let failed = |service: Service, note_of: &Option<(Service, String)>| note_of.as_ref().filter(|(s, _)| *s == service).map(|(_, why)| why.clone());
        let mut accounts_changed = false;

        section(ui, "Last.fm", |ui| {
            if !crate::scrobble::lastfm_available() {
                row(ui, "Not available", "This build of Oxytide has no Last.fm key.", |_| {});
            } else if !self.cfg.lastfm_session.is_empty() {
                let title = format!("Connected as {}", self.cfg.lastfm_user);
                if row(ui, &title, "The songs you listen to appear on your Last.fm profile.", |ui| action_button(ui, icons::LINK_BREAK, "Disconnect", false)).clicked() {
                    self.cfg.lastfm_user.clear();
                    self.cfg.lastfm_session.clear();
                    accounts_changed = true;
                }
            } else if let Some(page) = self.lastfm_page.clone() {
                let (again, cancel) = row(ui, "Waiting for Last.fm …", "Allow Oxytide on the page that opened in your browser.", |ui| {
                    let cancel = action_button(ui, icons::X, "Cancel", false).clicked();
                    // empty until Last.fm has answered
                    let again = !page.is_empty() && action_button(ui, icons::ARROW_SQUARE_OUT, "Open again", false).clicked();
                    (again, cancel)
                });
                if again {
                    open_url(&page);
                }
                if cancel {
                    self.lastfm_page = None;
                    self.scrobbler.send(ScrobbleCmd::CancelLastfm);
                }
            } else if row(ui, "Connect Last.fm", "Opens Last.fm in your browser, where you allow Oxytide to scrobble.", |ui| action_button(ui, icons::LINK, "Connect", true)).clicked() {
                self.scrobble_note = None;
                // shown as waiting at once; the page opens when Last.fm has answered
                self.lastfm_page = Some(String::new());
                self.scrobbler.send(ScrobbleCmd::LinkLastfm);
            }
            if let Some(why) = failed(Service::Lastfm, &self.scrobble_note) {
                note(ui, &format!("Could not connect: {why}"));
            }
        });

        section(ui, "ListenBrainz", |ui| {
            if self.cfg.listenbrainz_token.is_empty() {
                row_below(ui, "User token", "Find it on listenbrainz.org: Settings, then User token.", |ui| {
                    ui.horizontal(|ui| {
                        let width = (ui.available_width() - 140.0).clamp(160.0, 420.0);
                        let field = ui::glass_secret(ui, egui::Id::new("listenbrainz_token"), &mut self.listenbrainz_input, "Paste your token", width);
                        let ready = !self.listenbrainz_input.trim().is_empty() && !self.listenbrainz_checking;
                        let label = if self.listenbrainz_checking { "Checking …" } else { "Connect" };
                        let clicked = ui.add_enabled_ui(ready, |ui| action_button(ui, icons::LINK, label, true)).inner.clicked();
                        let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if ready && (clicked || entered) {
                            self.scrobble_note = None;
                            self.listenbrainz_checking = true;
                            self.scrobbler.send(ScrobbleCmd::LinkListenBrainz(self.listenbrainz_input.trim().to_string()));
                        }
                    });
                });
            } else {
                let title = format!("Connected as {}", self.cfg.listenbrainz_user);
                if row(ui, &title, "The songs you listen to appear on your ListenBrainz profile.", |ui| action_button(ui, icons::LINK_BREAK, "Disconnect", false)).clicked() {
                    self.cfg.listenbrainz_user.clear();
                    self.cfg.listenbrainz_token.clear();
                    accounts_changed = true;
                }
            }
            if let Some(why) = failed(Service::ListenBrainz, &self.scrobble_note) {
                note(ui, &format!("Could not connect: {why}"));
            }
        });

        section(ui, "When a song counts", |ui| {
            note(ui, "Once half of it or four minutes have played, whichever comes first. Skipped parts do not count, and songs shorter than 30 seconds never do. Listens that could not be sent are tried again while Oxytide runs.");
        });

        if accounts_changed {
            self.scrobbler.send(ScrobbleCmd::Accounts(self.cfg.scrobble_accounts()));
            self.touch();
        }
    }

    fn discord_page(&mut self, ui: &mut Ui) {
        page_header(ui, "Discord", "Show what you are listening to in your Discord status, with cover art, the artist's picture, progress and a button to open it on TIDAL.");

        section(ui, "Rich Presence", |ui| {
            let mut discord = self.cfg.discord;
            if switch_row(ui, &mut discord, "Show in Discord", "Discord has to run on this computer.") {
                self.cfg.discord = discord;
                if discord {
                    self.discord.send(DiscordCmd::Connect);
                    if let Some(track) = self.current.clone() {
                        let quality = self.now_quality.clone();
                        self.discord_track(&track, &quality);
                        self.discord.send(DiscordCmd::SetPlaying { playing: self.playing, position: self.position });
                    }
                } else {
                    self.discord.send(DiscordCmd::Disconnect);
                }
                self.touch();
            }
            divider(ui);
            let mut keep = self.cfg.discord_when_paused;
            if switch_row(ui, &mut keep, "Keep showing it while paused", "Off: the status disappears when you pause. On: it stays, without the running clock.") {
                self.cfg.discord_when_paused = keep;
                self.discord.send(DiscordCmd::KeepWhenPaused(keep));
                self.touch();
            }
        });

        let before = self.cfg.discord_format.clone();
        section(ui, "Your own texts", |ui| {
            note(ui, "Write what you like and put variables in curly braces. Click a variable below to add it to the field you are in.");
            ui.add_space(12.0);
            let fields: [(&str, &str); 5] = [
                ("Status name (“Listening to …”)", "{artist}"),
                ("Line 1", "{title}"),
                ("Line 2", "{artist}"),
                ("Cover hover text", "{release}"),
                ("Button text", "Listen on TIDAL"),
            ];
            for (i, (label, hint)) in fields.iter().enumerate() {
                ui.horizontal(|ui| {
                    // the fields line up behind labels of one width
                    let label_w = 210.0_f32.min(ui.available_width() * 0.4);
                    let (rect, _) = ui.allocate_exact_size(vec2(label_w, 40.0), egui::Sense::hover());
                    ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, *label, egui::FontId::proportional(13.5), ui::TEXT);
                    let format = &mut self.cfg.discord_format;
                    let text = match i {
                        0 => &mut format.name,
                        1 => &mut format.details,
                        2 => &mut format.state,
                        3 => &mut format.hover,
                        _ => &mut format.button_label,
                    };
                    let width = ui.available_width().min(420.0);
                    if ui::glass_input(ui, egui::Id::new(("discord_field", i)), text, hint, width, 1, 14.5).has_focus() {
                        self.discord_focus = i;
                    }
                });
                ui.add_space(2.0);
            }
            ui.add_space(8.0);
            ui.label(RichText::new("Variables").size(13.0).color(TEXT_DIM));
            let mut insert: Option<&str> = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (name, what) in crate::presence::VARIABLES {
                    let label = format!("{{{name}}}");
                    let width = 22.0 + label.chars().count() as f32 * 7.6;
                    if pill(ui, &label, false, width).on_hover_text(*what).clicked() {
                        insert = Some(name);
                    }
                }
            });
            if let Some(name) = insert {
                let format = &mut self.cfg.discord_format;
                let text = match self.discord_focus {
                    0 => &mut format.name,
                    1 => &mut format.details,
                    2 => &mut format.state,
                    3 => &mut format.hover,
                    _ => &mut format.button_label,
                };
                let _ = write!(text, "{{{name}}}");
            }
            divider(ui);
            switch_row(ui, &mut self.cfg.discord_format.show_button, "Show the button", "A button under the status that opens the song on TIDAL.");
            divider(ui);
            switch_row(ui, &mut self.cfg.discord_format.show_time, "Show the progress bar", "With the running clock.");
            divider(ui);
            if row(ui, "Reset the texts", "Back to what Oxytide shows by default.", |ui| action_button(ui, icons::ARROW_COUNTER_CLOCKWISE, "Reset", false).clicked()) {
                self.cfg.discord_format = crate::presence::DiscordFormat::default();
            }
        });
        if self.cfg.discord_format != before {
            self.discord.send(DiscordCmd::SetFormat(self.cfg.discord_format.clone()));
            self.touch();
        }

        section(ui, "Preview", |ui| self.discord_preview(ui));
    }

    /// The status as Discord would show it, for the song playing (or a made-up one).
    fn discord_preview(&mut self, ui: &mut Ui) {
        let info = match &self.current {
            Some(track) => {
                let meta = track.album.as_ref().and_then(|a| self.album_meta.get(&a.id)).and_then(std::clone::Clone::clone);
                self.presence_info(track, meta.as_ref())
            }
            None => crate::presence::Info {
                title: "Midnight Signals".into(),
                artist: "Neon Orchard".into(),
                main_artist: "Neon Orchard".into(),
                album: "Static Bloom".into(),
                duration: 227,
                track_no: 1,
                quality: "LOSSLESS".into(),
                explicit: false,
                meta: crate::presence::AlbumMeta { kind: Some("ALBUM".into()), year: "2024".into(), tracks: 10 },
            },
        };
        let format = &self.cfg.discord_format;
        let name = crate::presence::render(&format.name, &info);
        ui.label(RichText::new(format!("Listening to {}", if name.is_empty() { info.title.clone() } else { name })).size(12.5).color(TEXT_DIM));
        let line1 = crate::presence::render(&format.details, &info);
        ui.label(RichText::new(if line1.is_empty() { info.title.clone() } else { line1 }).strong().size(15.0));
        let line2 = crate::presence::render(&format.state, &info);
        if !line2.is_empty() {
            ui.label(RichText::new(line2).color(TEXT_DIM));
        }
        let hover = crate::presence::render(&format.hover, &info);
        if !hover.is_empty() {
            ui.label(RichText::new(format!("On the cover: {hover}")).size(12.0).color(TEXT_DIM));
        }
        if format.show_button {
            let label = crate::presence::render(&format.button_label, &info);
            ui.add_space(4.0);
            ui.label(RichText::new(format!("[ {} ]", if label.is_empty() { "Listen on TIDAL".to_string() } else { label })).size(12.5).color(ui::accent()));
        }
    }

    // ------------------------------------------------------------------- overlay

    fn overlay_page(&mut self, ui: &mut Ui) {
        page_header(
            ui,
            "Overlay & API",
            "Shows what plays (cover, title, artist, progress) in the bottom left corner of a transparent web page, for recordings and streams. It only runs on this computer.",
        );

        section(ui, "What to offer", |ui| {
            let mut on = self.cfg.overlay;
            if switch_row(ui, &mut on, "Overlay web page", "A browser source for OBS and other streaming apps: width and height of your canvas.") {
                self.cfg.overlay = on;
                self.touch();
            }
            divider(ui);
            let mut api = self.cfg.overlay_api;
            if switch_row(ui, &mut api, "API", "JSON with what plays, the next song, the cover and the progress, for scripts and widgets.") {
                self.cfg.overlay_api = api;
                self.touch();
            }
        });

        section(ui, "Who may see it", |ui| {
            let mut lan = self.cfg.overlay_lan;
            let help = if lan {
                "Anyone on your network can see what you play. Use this computer's address instead of 127.0.0.1 from other devices; your firewall may need to allow the port."
            } else {
                "Off: only this computer (127.0.0.1). On: the whole network (0.0.0.0)."
            };
            if switch_row(ui, &mut lan, "Reachable from other devices", help) {
                self.cfg.overlay_lan = lan;
                self.touch();
            }
            divider(ui);
            let mut any_origin = self.cfg.overlay_any_origin;
            let help = if any_origin { "Every web page open in your browser can then see what you play." } else { "Off: web pages can only read the API from the overlay itself." };
            if switch_row(ui, &mut any_origin, "Allow any website to read the API", help) {
                self.cfg.overlay_any_origin = any_origin;
                self.touch();
            }
            divider(ui);
            let mut port = self.cfg.overlay_port;
            row(ui, "Port", "Between 1024 and 65535.", |ui| {
                if ui.add(egui::DragValue::new(&mut port).range(1024..=65535)).changed() {
                    self.cfg.overlay_port = port;
                    self.touch();
                }
            });
        });

        if self.overlay.error.is_some() || (self.overlay.running() && (self.cfg.overlay || self.cfg.overlay_api)) {
            section(ui, "Addresses", |ui| {
                if let Some(err) = &self.overlay.error {
                    ui.label(RichText::new(err.clone()).color(ui::DANGER));
                    return;
                }
                let base = format!("http://127.0.0.1:{}", self.cfg.overlay_port);
                let mut urls = Vec::new();
                if self.cfg.overlay {
                    urls.push(("Overlay", format!("{base}/")));
                }
                if self.cfg.overlay_api {
                    urls.push(("API", format!("{base}/api/now")));
                }
                for (i, (what, url)) in urls.into_iter().enumerate() {
                    if i > 0 {
                        divider(ui);
                    }
                    if row(ui, what, &url, |ui| action_button(ui, icons::COPY, "Copy", false).clicked()) {
                        ui.ctx().copy_text(url.clone());
                        self.toast("Address copied".into());
                    }
                }
            });
        }

        section(ui, "How to use it", |ui| {
            note(ui, "Overlay: add the address as a browser source (OBS: Browser, width and height of your canvas). Options in the address: ?scale=1.5 for a bigger card, ?bar=0 without progress bar, ?hide=30 hides the card after 30 seconds.");
            ui.add_space(8.0);
            note(ui, "API, read-only: GET /api/now returns {playing, position, duration, progress, track, next} (each track with id, title, artist, artists, album, duration, cover, url); GET /api/cover returns the current cover picture.");
        });
    }

    // -------------------------------------------------------------------- system

    fn system_page(&mut self, ui: &mut Ui) {
        page_header(ui, "System", "How Oxytide fits into your desktop.");

        section(ui, "Desktop", |ui| {
            let mut media = self.cfg.media_keys;
            if switch_row(ui, &mut media, "Media keys and media controls",
                "Control Oxytide with your media keys and show the current track in your desktop's media widgets (KDE, GNOME, Waybar, playerctl …), the Windows media overlay or Now Playing on macOS.") {
                self.cfg.media_keys = media;
                self.system.set_media(media);
                self.touch();
            }
            divider(ui);
            let mut tray = self.cfg.tray;
            let help = if cfg!(target_os = "macos") {
                "An icon in the menu bar; a click opens its menu."
            } else {
                "Left click shows or hides the window, right click opens the menu. On Linux this works with KDE, Waybar, XFCE and other bars with StatusNotifier support; GNOME needs the “AppIndicator and KStatusNotifierItem Support” extension."
            };
            if switch_row(ui, &mut tray, if cfg!(target_os = "macos") { "Show icon in the menu bar" } else { "Show tray icon" }, help) {
                self.cfg.tray = tray;
                self.system.set_tray(tray);
                if !tray && self.window_hidden {
                    self.show_window();
                }
                self.touch();
            }
            divider(ui);
            let mut close_to_tray = self.cfg.close_to_tray;
            let help = match (self.cfg.tray, cfg!(target_os = "macos")) {
                (true, true) => "Closing the window only hides Oxytide; the music keeps playing. The Dock icon brings it back; “Quit” in the menu or Cmd+Q exits the app.",
                (true, false) => "Closing the window only hides Oxytide; the music keeps playing. “Quit” in the tray menu exits the app.",
                (false, true) => "Needs the icon in the menu bar.",
                (false, false) => "Needs the tray icon.",
            };
            let label = if cfg!(target_os = "macos") { "Keep running when the window is closed" } else { "Keep running in the tray when closed" };
            let changed = ui.add_enabled_ui(self.cfg.tray, |ui| switch_row(ui, &mut close_to_tray, label, help)).inner;
            if changed {
                self.cfg.close_to_tray = close_to_tray;
                self.touch();
            }
            divider(ui);
            let mut handler = self.cfg.link_handler;
            let help = if cfg!(target_os = "macos") {
                "Makes Oxytide the app for such links, also when TIDAL's or Spotify's app is installed; switched off, macOS chooses. Normal web addresses (https://open.spotify.com/…, https://tidal.com/…) always open in the browser, as no app can intercept them – copy them into the search field instead."
            } else {
                "Browsers then ask whether to open such links in Oxytide. Normal web addresses (https://open.spotify.com/…, https://tidal.com/…) always open in the browser, as no app can intercept them – copy them into the search field instead."
            };
            if switch_row(ui, &mut handler, "Open spotify: and tidal: links in Oxytide", help) {
                self.cfg.link_handler = handler;
                std::thread::spawn(move || crate::desktop::set_link_handler(handler));
                self.touch();
            }
        });

        section(ui, "Storage", |ui| {
            let total = self.cache_total.get(crate::cache::total_size);
            let help = format!("Covers and lists that Oxytide keeps to start fast: {}. Nothing in it is needed; it is made again as you listen.", human_bytes(total));
            if row(ui, "Cache", &help, |ui| action_button(ui, icons::TRASH, "Clear", false).clicked()) {
                crate::cache::clear_all();
                self.cache_total.reset();
                // what was shown from the cache is loaded again
                self.textures.clear();
                self.requested.clear();
                self.blur_tex.clear();
                self.wall_tried.clear();
                self.toast("Cache cleared".into());
            }
            ui.ctx().request_repaint_after(Duration::from_secs(3));
        });

        section(ui, "Updates", |ui| self.update_settings(ui));
    }

    fn update_settings(&mut self, ui: &mut Ui) {
        let busy = matches!(self.update.status, UpdateStatus::Checking | UpdateStatus::Downloading(_));
        let status = match &self.update.status {
            UpdateStatus::Checking => "Checking…".to_string(),
            UpdateStatus::UpToDate => "You are up to date.".to_string(),
            UpdateStatus::Failed(e) => ellipsize(e, 70),
            _ => String::new(),
        };
        let check = row(ui, &format!("Oxytide {}", update::VERSION), &status, |ui| {
            if busy {
                ui.spinner();
                false
            } else {
                action_button(ui, icons::ARROW_CLOCKWISE, "Check now", false).clicked()
            }
        });
        if check {
            self.update.last_check = Some(Instant::now());
            self.update.status = UpdateStatus::Checking;
            self.updater.check(true);
        }

        let blocked = update::cannot_self_update();
        let mut install = false;
        let mut restart = false;
        if let Some(release) = self.update.available.clone() {
            ui.add_space(10.0);
            ui::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(format!("Version {} is available", release.version)).strong().color(ui::accent()));
                if !release.notes.is_empty() {
                    // the release notes, shown the way GitHub shows them
                    let notes: String = release.notes.chars().take(8000).collect();
                    ui.add_space(6.0);
                    crate::markdown::show(ui, &notes);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| match &self.update.status {
                    UpdateStatus::Installed => {
                        restart = action_button(ui, icons::ARROW_CLOCKWISE, "Restart now", true).clicked();
                    }
                    UpdateStatus::Downloading(p) => {
                        ui.add(egui::ProgressBar::new(*p).desired_width(220.0).show_percentage());
                    }
                    _ => {
                        if release.asset.is_some() && blocked.is_none() {
                            install = action_button(ui, icons::DOWNLOAD_SIMPLE, "Update now", true).clicked();
                        }
                        if !release.page.is_empty() && action_button(ui, icons::ARROW_SQUARE_OUT, "View release", false).clicked() {
                            open_url(&release.page);
                        }
                    }
                });
            });
        }
        divider(ui);
        let mut check = self.cfg.check_updates;
        if switch_row(ui, &mut check, "Check for updates at startup", "Asks GitHub for a newer release when Oxytide starts.") {
            self.cfg.check_updates = check;
            self.touch();
        }
        divider(ui);
        let mut auto = self.cfg.auto_update;
        let help = match &blocked {
            Some(reason) if update::supported() => reason.clone(),
            Some(_) => "Updates from within the app are not available on this system.".to_string(),
            None => "A new version is downloaded and installed by itself; it starts with the next launch.".to_string(),
        };
        let changed = ui.add_enabled_ui(blocked.is_none(), |ui| switch_row(ui, &mut auto, "Install updates automatically", &help)).inner;
        if changed {
            self.cfg.auto_update = auto;
            self.touch();
        }
        if install {
            self.start_update_install();
        }
        if restart {
            update::start_new_instance();
            self.quitting = true;
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    // ------------------------------------------------------------------- account

    fn account_page(&mut self, ui: &mut Ui) {
        page_header(ui, "Account", "");
        let user = self.user.as_ref().map(|u| (u.name.clone(), u.country.clone()));
        section(ui, "TIDAL", |ui| {
            let (name, country) = user.unwrap_or_default();
            if row(ui, &name, &format!("Region {country}"), |ui| action_button(ui, icons::SIGN_OUT, "Sign out", false).clicked()) {
                self.settings_open = false;
                self.logout();
            }
        });
        section(ui, "About", |ui| {
            ui.label(RichText::new(format!("Oxytide {}", env!("CARGO_PKG_VERSION"))).strong().size(15.0));
            ui.add_space(2.0);
            note(ui, "Oxytide is free software under the GNU GPL v3.");
            divider(ui);
            ui.label(RichText::new("Credits").size(14.5));
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                ui.label(RichText::new("The Wave cover transition is based on").size(12.5).color(TEXT_DIM));
                ui.hyperlink_to(RichText::new("Radiant Lyrics").size(12.5), "https://radiant-lyrics.org");
                ui.label(RichText::new("by meowarex (GPL-3.0), which is based on the DJ cover transitions by").size(12.5).color(TEXT_DIM));
                ui.hyperlink_to(RichText::new("visiuun").size(12.5), "https://github.com/visiuun/tidaluna-plugins");
                ui.label(RichText::new(".").size(12.5).color(TEXT_DIM));
            });
        });
    }
}

// ----------------------------------------------------------------------- shortcuts

fn shortcuts_page(ui: &mut Ui) {
    page_header(ui, "Keyboard shortcuts", "They work anywhere in the window, except while you type in a field.");
    // arrows come from the icon font; the text font has none
    let (l, r, u, d) = (icons::ARROW_LEFT, icons::ARROW_RIGHT, icons::ARROW_UP, icons::ARROW_DOWN);
    let groups: [(&str, Vec<(String, &str)>); 2] = [
        (
            "Playback",
            vec![
                ("Space".to_string(), "Play / Pause"),
                (format!("Ctrl+{r} / Ctrl+{l}"), "Next / previous song"),
                (format!("{r} / {l}"), "Seek 10 seconds forward / back"),
                (format!("{u} / {d}"), "Volume up / down"),
                ("M".to_string(), "Mute"),
            ],
        ),
        ("Window", vec![("Ctrl+F / /".to_string(), "Search"), ("Esc".to_string(), "Leave the full-screen player")]),
    ];
    for (caption, entries) in groups {
        section(ui, caption, |ui| {
            for (i, (keys, what)) in entries.iter().enumerate() {
                if i > 0 {
                    divider(ui);
                }
                // each entry: alternatives separated by " / ", keys within one by "+"
                row(ui, what, "", |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for (j, combo) in keys.split(" / ").collect::<Vec<_>>().into_iter().rev().enumerate() {
                        if j > 0 {
                            ui.label(RichText::new("or").size(11.5).color(TEXT_DIM));
                        }
                        for (k, key) in combo.split('+').collect::<Vec<_>>().into_iter().rev().enumerate() {
                            if k > 0 {
                                ui.label(RichText::new("+").size(11.5).color(TEXT_DIM));
                            }
                            ui::keycap(ui, key);
                        }
                    }
                });
            }
        });
    }
}

/// How much of the allowed space is used: a thin bar that turns warm near the end.
fn usage_bar(ui: &mut Ui, share: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 3.0, ui::with_alpha(ui::TEXT, 20));
    let color = if share > 0.9 { ui::WARN } else { ui::accent() };
    let mut filled = rect;
    filled.set_width(rect.width() * share);
    p.rect_filled(filled, 3.0, color);
}

/// "44.1 kHz", "96 kHz".
fn khz(rate: u32) -> String {
    if rate.is_multiple_of(1000) { format!("{} kHz", rate / 1000) } else { format!("{:.1} kHz", f64::from(rate) / 1000.0) }
}

fn capitalise(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

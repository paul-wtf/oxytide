//! The jam on screen: the dialogs that start or join one, the panel next to the queue, and the
//! settings page.

use eframe::egui::{self, RichText, Ui};

use super::jam::{clip_chars, invitation, read_invitation, JamIntent};
use super::settings_kit::{divider, note, page_header, row, row_below, section};
use super::{pointer_on_hover, App, Dialog, TEXT_DIM};
use crate::config::{DEFAULT_JAM_SERVER, JAM_OFFSET_MAX_MS};
use crate::jam::code::Code;
use crate::jam::direct::Path;
use crate::jam::room::{Member, Settings};
use crate::jam::seal::SenderId;
use crate::jam::JamCmd;
use crate::ui::{self, icons};

/// The longest name in a jam (characters).
const NAME_MAX: usize = 32;
const IP_NOTICE: &str = "Everyone in the jam, and the server if you use one, can see your IP address. Each person streams with their own TIDAL account.";
const SERVER_HELP: &str = "Leave empty for the built-in server. To jam on your local network, clear the server when you start or join a jam. See docs/jam-server.md to run your own.";
const FIREWALL_NOTICE: &str = "Windows may ask to allow Oxytide through the firewall.";
const DIRECT_TITLE: &str = "Connect directly";
const DIRECT_HELP: &str = "Your friends connect straight to you; the server only introduces you. Falls back to the server if your networks don't allow it.";
const DISCORD_TITLE: &str = "Join from Discord";
const DISCORD_HELP: &str = "Friends see a Join button on your Discord status. Discord gets the jam code.";
const NEEDS_SERVER: &str = "Needs a server";
const DISCORD_OFF: &str = "Turn on the Discord status first";
const COMING_SOON: &str = "Coming soon";
const LIVES_HERE: &str = "The jam lives on your computer while this is on.";

/// Why connecting directly cannot be switched on, if it cannot.
fn direct_blocked(server: &str) -> Option<&'static str> {
    server.trim().is_empty().then_some(NEEDS_SERVER)
}

/// Why joining from Discord cannot be switched on: on the local network, everyone's Discord
/// friends would see a button that only works at home.
#[allow(clippy::unnecessary_wraps, reason = "until joining from Discord is there (plan Task 9), it is always blocked")]
fn discord_blocked(server: &str, status_on: bool) -> Option<&'static str> {
    if server.trim().is_empty() {
        Some(NEEDS_SERVER)
    } else if !status_on {
        Some(DISCORD_OFF)
    } else {
        Some(COMING_SOON)
    }
}

/// The settings a jam starts with, from the start dialog's switches (what cannot be on is off).
fn start_settings(server: &str, direct: bool, discord: bool, status_on: bool) -> Settings {
    Settings { direct: direct && direct_blocked(server).is_none(), discord: discord && discord_blocked(server, status_on).is_none() }
}

/// A switch with a BETA badge, its help, and why it is grey if it is. True when it changed.
fn beta_switch(ui: &mut Ui, on: &mut bool, title: &str, help: &str, blocked: Option<&str>) -> bool {
    let mut shown = *on && blocked.is_none();
    let mut changed = false;
    ui.horizontal_top(|ui| {
        ui.add_enabled_ui(blocked.is_none(), |ui| changed = ui::switch(ui, &mut shown).changed());
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(14.5).color(ui::TEXT));
                ui::beta(ui);
            });
            ui.add(egui::Label::new(RichText::new(help).size(12.0).color(TEXT_DIM)).wrap());
            if let Some(why) = blocked {
                ui.label(RichText::new(format!("{}  {why}", icons::INFO)).size(12.0).color(TEXT_DIM));
            }
        });
    });
    if changed {
        *on = shown;
    }
    changed
}

/// How this app reaches the jam, as the panel says it.
fn path_line(lan: bool, path: Option<Path>) -> (&'static str, &'static str) {
    match (lan, path) {
        (true, _) | (_, Some(Path::Lan)) => (icons::WIFI_HIGH, "Local network"),
        (_, Some(Path::Direct)) => (icons::LIGHTNING, "Direct"),
        (_, Some(Path::Tunnel)) => (icons::ARROWS_LEFT_RIGHT, "Through the server"),
        (false, None) => (icons::GLOBE, "Via server"),
    }
}

/// What a jam dialog decided.
pub(super) enum JamDone {
    Go(JamIntent),
    Kick(SenderId),
}

/// A small caption over a field.
fn caption(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(12.0).color(TEXT_DIM));
}

/// Who sees what, and (on the local network, under Windows) the firewall.
fn notices(ui: &mut Ui, lan: bool) {
    ui.add(egui::Label::new(RichText::new(IP_NOTICE).size(12.5).color(TEXT_DIM)).wrap());
    if lan && cfg!(windows) {
        ui.add(egui::Label::new(RichText::new(FIREWALL_NOTICE).size(12.5).color(TEXT_DIM)).wrap());
    }
}

/// Two buttons, the first one only when `ok`: (first clicked, cancelled).
fn buttons(ui: &mut Ui, first: RichText, ok: bool) -> (bool, bool) {
    let (mut done, mut cancel) = (false, false);
    ui.horizontal(|ui| {
        done = ui.add_enabled(ok, egui::Button::new(first)).clicked();
        cancel = ui.button("Cancel").clicked();
    });
    (done && ok, cancel)
}

/// The people in a room as the panel lists them: the creator first, then as they came.
fn people(members: &[Member], creator: Option<SenderId>) -> Vec<&Member> {
    let mut list: Vec<&Member> = members.iter().filter(|m| m.left_seq.is_none()).collect();
    list.sort_by_key(|m| (Some(m.sender) != creator, m.joined_seq));
    list
}

impl App {
    /// The jam's dialogs: what stays open, and what was decided.
    pub(super) fn jam_dialog(&mut self, ui: &mut Ui, dialog: Dialog) -> (Option<Dialog>, Option<JamDone>) {
        match dialog {
            Dialog::JamJoin { mut code, mut server, error } => {
                ui.heading("Join a jam");
                ui.add_space(8.0);
                caption(ui, "Code");
                let field = ui::glass_input(ui, egui::Id::new("jam_code"), &mut code, "XXXX-XXXX-XXXX-XXXX", f32::INFINITY, 1, 16.0);
                // a whole invitation pasted in: the code goes here, the server below
                if let Some((c, s)) = read_invitation(&code) {
                    code = c.display();
                    server = s.unwrap_or_default();
                }
                let parsed = Code::parse(&code);
                if !code.trim().is_empty() {
                    let (icon, text, color) = match parsed {
                        Some(_) => (icons::CHECK_CIRCLE, "That is a jam code", ui::accent()),
                        None => (icons::WARNING_CIRCLE, "16 letters and digits, as the jam shows them", TEXT_DIM),
                    };
                    ui.label(RichText::new(format!("{icon}  {text}")).size(12.0).color(color));
                }
                ui.add_space(6.0);
                caption(ui, "Server");
                ui::glass_input(ui, egui::Id::new("jam_server"), &mut server, "empty = local network", f32::INFINITY, 1, 14.5);
                ui.add_space(10.0);
                notices(ui, server.trim().is_empty());
                if let Some(e) = &error {
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(RichText::new(e).size(13.0).color(ui::DANGER)).wrap());
                }
                ui.add_space(10.0);
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let (join, cancel) = buttons(ui, RichText::new("Join"), parsed.is_some());
                match parsed {
                    Some(code) if join || enter => (None, Some(JamDone::Go(JamIntent::Join { code, server }))),
                    _ if cancel => (None, None),
                    _ => (Some(Dialog::JamJoin { code, server, error }), None),
                }
            }
            Dialog::JamStart { mut name, mut server, mut direct, mut discord } => {
                ui.heading("Start a jam");
                ui.add_space(8.0);
                let asks_name = self.cfg.jam_name.trim().is_empty();
                let mut enter = false;
                if asks_name {
                    caption(ui, "Your name");
                    let field = ui::glass_input(ui, egui::Id::new("jam_start_name"), &mut name, "What the others see", f32::INFINITY, 1, 15.0);
                    clip_chars(&mut name, NAME_MAX);
                    enter |= field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(6.0);
                }
                caption(ui, "Server");
                let field = ui::glass_input(ui, egui::Id::new("jam_start_server"), &mut server, "empty = local network", f32::INFINITY, 1, 14.5);
                enter |= field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.add_space(10.0);
                if beta_switch(ui, &mut direct, DIRECT_TITLE, DIRECT_HELP, direct_blocked(&server)) {
                    self.cfg.jam_direct = direct;
                    self.touch();
                }
                ui.add_space(6.0);
                if beta_switch(ui, &mut discord, DISCORD_TITLE, DISCORD_HELP, discord_blocked(&server, self.cfg.discord)) {
                    self.cfg.jam_discord = discord;
                    self.touch();
                }
                ui.add_space(10.0);
                notices(ui, server.trim().is_empty());
                ui.add_space(10.0);
                let ok = !asks_name || !name.trim().is_empty();
                let (start, cancel) = buttons(ui, RichText::new("Start"), ok);
                if (start || enter) && ok {
                    if asks_name {
                        self.cfg.jam_name = name.trim().to_string();
                        self.touch();
                    }
                    let settings = start_settings(&server, direct, discord, self.cfg.discord);
                    (None, Some(JamDone::Go(JamIntent::Start { server, settings })))
                } else if cancel {
                    (None, None)
                } else {
                    (Some(Dialog::JamStart { name, server, direct, discord }), None)
                }
            }
            Dialog::JamName { mut name, then } => {
                ui.heading("Choose a name");
                ui.add_space(8.0);
                caption(ui, "Your name in jams");
                let field = ui::glass_input(ui, egui::Id::new("jam_name"), &mut name, "What the others see", f32::INFINITY, 1, 15.0);
                clip_chars(&mut name, NAME_MAX);
                ui.label(RichText::new("You can change it later in Settings, Jam.").size(12.0).color(TEXT_DIM));
                ui.add_space(10.0);
                let lan = match &then {
                    JamIntent::Start { server, .. } | JamIntent::Join { server, .. } => server.trim().is_empty(),
                };
                notices(ui, lan);
                ui.add_space(10.0);
                let ok = !name.trim().is_empty();
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let (go, cancel) = buttons(ui, RichText::new("Continue"), ok);
                if (go || enter) && ok {
                    self.cfg.jam_name = name.trim().to_string();
                    self.touch();
                    (None, Some(JamDone::Go(then)))
                } else if cancel {
                    (None, None)
                } else {
                    (Some(Dialog::JamName { name, then }), None)
                }
            }
            Dialog::JamKick { sender, name } => {
                ui.heading(format!("Remove {name}?"));
                ui.add_space(8.0);
                ui.label("Everyone else moves to a new code.");
                ui.add_space(10.0);
                let (remove, cancel) = buttons(ui, RichText::new("Remove").color(ui::DANGER), true);
                if remove {
                    (None, Some(JamDone::Kick(sender)))
                } else if cancel {
                    (None, None)
                } else {
                    (Some(Dialog::JamKick { sender, name }), None)
                }
            }
            other => (Some(other), None),
        }
    }

    pub(super) fn jam_done(&mut self, done: JamDone) {
        match done {
            JamDone::Go(intent) => self.jam_begin(intent),
            JamDone::Kick(sender) => {
                if let Some(state) = &self.jam {
                    state.jam.send(JamCmd::Kick(sender));
                }
            }
        }
    }

    /// The jam tab next to the queue: the code to share, who is in, and the way out.
    pub(super) fn jam_panel(&mut self, ui: &mut Ui) {
        let Some(state) = &self.jam else { return };
        let room = state.room.clone();
        let (me, code, server, reconnecting, path) = (state.me, state.code.clone(), state.server.clone(), state.reconnecting, state.path);
        let creator = room.creator == Some(me);
        let mut settings = room.settings;
        let mut copy = false;
        let mut kick = None;
        let mut leave = false;
        egui::ScrollArea::vertical().id_salt("jam_scroll").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            if reconnecting {
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    egui::Frame::new()
                        .fill(ui::with_alpha(ui::WARN, 28))
                        .corner_radius(egui::CornerRadius::same(12))
                        .inner_margin(egui::Margin::symmetric(10, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new().size(12.0).color(ui::WARN));
                                ui.label(RichText::new("Reconnecting…").size(12.5).color(ui::WARN));
                            });
                        });
                });
                ui.add_space(8.0);
            }
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                caption(ui, "Code");
            });
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.label(RichText::new(code.display()).monospace().size(19.0).strong());
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::click());
                pointer_on_hover(&resp);
                let color = if resp.hovered() { ui::TEXT } else { TEXT_DIM };
                ui::paint_icon(ui.painter(), rect.center(), icons::COPY, 17.0, color, egui::FontFamily::Proportional);
                copy = resp.on_hover_text("Copy the code").clicked();
            });
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                let mode = match &server {
                    Some(s) => format!("{}  Server {s}", icons::GLOBE),
                    None => format!("{}  Local network", icons::WIFI_HIGH),
                };
                ui.label(RichText::new(mode).size(12.5).color(TEXT_DIM));
            });
            ui.add_space(16.0);
            let list = people(&room.members, room.creator);
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                caption(ui, &format!("People · {}", list.len()));
            });
            for m in list {
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), egui::Sense::hover());
                if resp.hovered() {
                    ui.painter().rect_filled(rect, 8.0, ui::CARD);
                }
                let mut x = rect.left() + 12.0;
                let y = rect.center().y;
                if room.creator == Some(m.sender) {
                    ui::paint_icon(ui.painter(), egui::pos2(x + 8.0, y), icons::CROWN, 15.0, ui::WARN, egui::FontFamily::Proportional);
                } else {
                    ui::paint_icon(ui.painter(), egui::pos2(x + 8.0, y), icons::USER, 15.0, TEXT_DIM, egui::FontFamily::Proportional);
                }
                x += 24.0;
                let name = ui.painter().text(egui::pos2(x, y), egui::Align2::LEFT_CENTER, super::ellipsize(&m.name, 26), egui::FontId::proportional(14.0), ui::TEXT);
                let mut tags = Vec::new();
                if m.sender == me {
                    tags.push("you");
                }
                if m.server_no.is_none() {
                    tags.push("away");
                }
                if !tags.is_empty() {
                    ui.painter().text(egui::pos2(name.right() + 8.0, y), egui::Align2::LEFT_CENTER, tags.join(" · "), egui::FontId::proportional(12.0), TEXT_DIM);
                }
                if creator && m.sender != me {
                    let k = egui::Rect::from_center_size(egui::pos2(rect.right() - 20.0, y), egui::vec2(28.0, 28.0));
                    let kr = ui.interact(k, egui::Id::new(("jam_kick", m.sender)), egui::Sense::click());
                    pointer_on_hover(&kr);
                    let color = if kr.hovered() { ui::DANGER } else { TEXT_DIM };
                    ui::paint_icon(ui.painter(), k.center(), icons::USER_MINUS, 16.0, color, egui::FontFamily::Proportional);
                    if kr.on_hover_text("Remove from the jam").clicked() {
                        kick = Some((m.sender, m.name.clone()));
                    }
                }
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                caption(ui, "Settings");
            });
            egui::Frame::new().inner_margin(egui::Margin { left: 8, right: 8, top: 2, bottom: 0 }).show(ui, |ui| {
                let server_text = server.as_deref().unwrap_or_default();
                // only the creator changes them (why one is grey is the creator's matter); everyone
                // sees them as they are
                let (direct_why, discord_why) = if creator { (direct_blocked(server_text), discord_blocked(server_text, self.cfg.discord)) } else { (None, None) };
                ui.add_enabled_ui(creator, |ui| {
                    beta_switch(ui, &mut settings.direct, DIRECT_TITLE, DIRECT_HELP, direct_why);
                    ui.add_space(4.0);
                    beta_switch(ui, &mut settings.discord, DISCORD_TITLE, DISCORD_HELP, discord_why);
                });
                ui.add_space(4.0);
                if creator && room.settings.direct {
                    ui.add(egui::Label::new(RichText::new(LIVES_HERE).size(12.0).color(TEXT_DIM)).wrap());
                } else {
                    let (icon, text) = path_line(server.is_none(), path);
                    ui.label(RichText::new(format!("{icon}  {text}")).size(12.5).color(TEXT_DIM));
                }
            });
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                leave = ui.add(egui::Button::new(RichText::new(format!("{}  Leave jam", icons::SIGN_OUT)).color(ui::DANGER))).clicked();
            });
        });
        if creator && settings != room.settings {
            if let Some(state) = &self.jam {
                state.jam.send(JamCmd::Settings(settings));
            }
        }
        if copy {
            ui.ctx().copy_text(invitation(&code, server.as_deref()));
            self.toast("Jam code copied".into());
        }
        if let Some((sender, name)) = kick {
            self.dialog = Some(Dialog::JamKick { sender, name });
        }
        if leave {
            self.jam_leave(Some("You left the jam".into()));
        }
    }

    /// Who added the song at `index` of the queue (in a jam: the room's queue, in the same order).
    pub(super) fn jam_added_by(&self, index: usize) -> Option<String> {
        let state = self.jam.as_ref()?;
        let entry = state.room.queue.get(index)?;
        Some(state.room.member(entry.added_by).map_or_else(|| "someone who left".to_string(), |m| m.name.clone()))
    }

    /// Who added the song playing now.
    pub(super) fn jam_added_now(&self) -> Option<String> {
        let state = self.jam.as_ref()?;
        let entry = state.room.current()?;
        Some(state.room.member(entry.added_by).map_or_else(|| "someone who left".to_string(), |m| m.name.clone()))
    }

    /// How many are in the jam (for the player bar), if one is on.
    pub(super) fn jam_people(&self) -> Option<usize> {
        let state = self.jam.as_ref()?;
        Some(state.room.members.iter().filter(|m| m.left_seq.is_none()).count())
    }

    pub(super) fn jam_page(&mut self, ui: &mut Ui) {
        page_header(ui, "Jam", "Listen together: everyone in a jam hears the same song at the same moment, and anyone can play, pause, skip or change the queue.");
        let mut changed = false;
        let width = (ui.available_width() - 40.0).clamp(160.0, 420.0);
        section(ui, "Connection", |ui| {
            row_below(ui, "Server", SERVER_HELP, |ui| {
                changed |= ui::glass_input(ui, egui::Id::new("jam_server_setting"), &mut self.cfg.jam_server, DEFAULT_JAM_SERVER, width, 1, 14.5).changed();
            });
        });
        section(ui, "You", |ui| {
            row_below(ui, "Your name", "What the others in a jam see. It is never taken from your TIDAL account.", |ui| {
                changed |= ui::glass_input(ui, egui::Id::new("jam_name_setting"), &mut self.cfg.jam_name, "Your name in jams", width, 1, 14.5).changed();
                clip_chars(&mut self.cfg.jam_name, NAME_MAX);
            });
            divider(ui);
            row(ui, "Delay correction", "Bluetooth headphones lag behind: move this up until you hear the music at the same time as the others.", |ui| {
                ui.spacing_mut().slider_width = 200.0;
                changed |= ui.add(egui::Slider::new(&mut self.cfg.jam_offset_ms, -JAM_OFFSET_MAX_MS..=JAM_OFFSET_MAX_MS).suffix(" ms")).changed();
            });
        });
        section(ui, "Privacy", |ui| note(ui, IP_NOTICE));
        if changed {
            self.touch();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(sender: u8, name: &str, joined_seq: u64, left: bool) -> Member {
        Member { sender: [sender; 8], server_no: Some(1), name: name.into(), public: [0; 32], latency_ms: 0, joined_seq, left_seq: left.then_some(joined_seq + 1) }
    }

    #[test]
    fn the_creator_comes_first_and_those_gone_not_at_all() {
        let members = vec![member(1, "Ann", 1, false), member(2, "Bo", 2, true), member(3, "Cy", 3, false), member(4, "Di", 0, false)];
        let names: Vec<&str> = people(&members, Some([3; 8])).iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Cy", "Di", "Ann"]);
    }

    #[test]
    fn direct_needs_a_server() {
        assert_eq!(direct_blocked(""), Some("Needs a server"));
        assert_eq!(direct_blocked("   "), Some("Needs a server"));
        assert_eq!(direct_blocked("jam.example.org"), None);
    }

    #[test]
    fn starting_takes_the_dialogs_settings() {
        use crate::jam::room::Settings;
        assert_eq!(start_settings("jam.example.org", true, false, true), Settings { direct: true, discord: false });
        // without a server there is nothing to connect directly through
        assert_eq!(start_settings("", true, false, true), Settings::default());
        // (joining from Discord comes in a later step)
        assert_eq!(start_settings("jam.example.org", false, true, true), Settings::default());
    }
}

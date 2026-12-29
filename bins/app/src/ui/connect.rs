//! Connection: a form when disconnected, one compact line when connected.

use sppy_client_core::api::{ConnState, Snapshot, UiCommand};
use sppy_client_core::config::{DeliveryMode, SavedServer};
use sppy_client_core::netaddr;
use sppy_common::link::ServerAddress;
use sppy_proto::ErrorCode;

use super::theme;
use crate::app::SppyApp;

pub fn state_text(c: &ConnState) -> String {
    match c {
        ConnState::Idle => "Not connected".into(),
        ConnState::Connecting => "Connecting…".into(),
        ConnState::Connected => "Connected".into(),
        ConnState::Reconnecting { attempt, refused } => match refused {
            None => format!("Server unavailable, reconnecting (attempt {attempt})"),
            Some(ErrorCode::NicknameTaken) => {
                format!("This nickname is taken, trying again (attempt {attempt})")
            }
            Some(_) => format!("The server is busy, trying again (attempt {attempt})"),
        },
        ConnState::Rejected(code) => sppy_client_core::notice::reject_text(code, ""),
    }
}

/// Why the server would refuse this nickname (`None` also while it is empty). The field
/// stops at the limit; a longer one can still come from client.toml.
fn nickname_problem(nickname: &str) -> Option<String> {
    let len = nickname.trim().chars().count();
    let max = sppy_proto::MAX_NICKNAME_CHARS;
    if len > max {
        return Some(format!("A nickname is up to {max} characters (this one has {len})."));
    }
    (len > 0 && sppy_common::text::nickname(nickname).is_none())
        .then(|| "A nickname cannot have line breaks or invisible characters.".to_owned())
}

/// The servers joined before, the last one first: what the list calls each, and its link.
/// Another room of a server, or a changed invite link, has the same address: such are told
/// apart by the end of the link's token.
fn earlier_servers(servers: &[SavedServer]) -> Vec<(String, &str)> {
    let server = |s: &SavedServer| sppy_common::link::parse_address(&s.address).ok();
    let name = |s: &SavedServer| match server(s) {
        Some(a) => {
            let link = ServerAddress { token: None, pin: None, ..a }.to_link();
            link.trim_start_matches("sppys://").to_owned()
        }
        None => s.address.clone(),
    };
    let names: Vec<String> = servers.iter().map(name).collect();
    let named = servers.iter().zip(&names).map(|(s, name)| {
        let alone = names.iter().filter(|n| *n == name).count() == 1;
        let token = server(s).and_then(|a| a.token).filter(|_| !alone);
        let label = match token {
            Some(token) => {
                let skip = token.chars().count().saturating_sub(4);
                format!("{name} (…{})", token.chars().skip(skip).collect::<String>())
            }
            None => name.clone(),
        };
        (label, s.address.as_str())
    });
    named.rev().collect()
}

/// How library files reach me. Not shown while I host: my library is my own folders, so
/// its files always play from my disk (and links always stream).
fn mode_switch(app: &mut SppyApp, ui: &mut egui::Ui, snap: &Snapshot) {
    if app.host.is_some() {
        return;
    }
    let mut mode = snap.local.mode;
    theme::segmented(
        ui,
        &mut mode,
        &[(DeliveryMode::Stream, "Stream"), (DeliveryMode::Preload, "Preload")],
    )
    .on_hover_text(
        "Stream: play files directly from the server.\nPreload: download each file before playing it.",
    );
    if mode != snap.local.mode {
        app.change_config(|c| c.mode = mode);
        app.send(UiCommand::SetMode(mode));
    }
}

/// Which address goes into the invite link: one of this computer's, or one typed in.
fn invite_host_choice(app: &mut SppyApp, ui: &mut egui::Ui) {
    if app.ui.custom_host.is_some() {
        custom_host_edit(app, ui);
        return;
    }
    let (options, chosen) = app.invite_hosts();
    let other = options.len();
    let mut picked = chosen;
    let current = options.get(chosen).map(|o| o.label()).unwrap_or_default();
    egui::ComboBox::from_id_salt("invite-host")
        .selected_text(current)
        .show_ui(ui, |ui| {
            for (i, o) in options.iter().enumerate() {
                ui.selectable_value(&mut picked, i, o.label());
            }
            ui.separator();
            ui.selectable_value(&mut picked, other, "Other address…");
        })
        .response
        .on_hover_text("Address put into the invite link: pick the one others can reach");
    if picked == other {
        app.ui.custom_host = Some(app.config.host.public_address.clone().unwrap_or_default());
        app.ui.focus_custom_host = true;
    } else if picked != chosen {
        let key = options[picked].key();
        app.change_config(|c| c.invite_host = Some(key.clone()));
    }
}

/// Text field for an address others reach this computer at (saved as the public address).
fn custom_host_edit(app: &mut SppyApp, ui: &mut egui::Ui) {
    let Some(text) = app.ui.custom_host.as_mut() else { return };
    let edit = ui
        .add(egui::TextEdit::singleline(text).hint_text("host or host:port").desired_width(200.0));
    // Once: after that the keyboard is where the user clicked, in the chat for one.
    if std::mem::take(&mut app.ui.focus_custom_host) {
        edit.request_focus();
    }
    let parsed = netaddr::parse_custom_host(text);
    let left_with = |key| edit.lost_focus() && ui.input(|i| i.key_pressed(key));
    let (enter, escape) = (left_with(egui::Key::Enter), left_with(egui::Key::Escape));
    if enter && parsed.is_err() {
        edit.request_focus();
    }
    let ok = ui.add_enabled(parsed.is_ok(), egui::Button::new("OK")).clicked();
    let cancel = ui.button("Cancel").clicked() || escape;
    if let Err(e) = &parsed
        && !text.trim().is_empty()
    {
        ui.colored_label(super::RED, *e);
    }
    if cancel {
        app.ui.custom_host = None;
    } else if (ok || enter)
        && let Ok(host) = parsed
    {
        app.change_config(|c| {
            c.host.public_address = Some(host.clone());
            c.invite_host = Some(host.clone());
        });
        app.ui.custom_host = None;
    }
}

/// The room's name when the server has several and this is not the main one.
fn room_name(room: &sppy_proto::RoomState) -> Option<&str> {
    (room.room_id != sppy_proto::RoomId::main()).then_some(room.room_id.0.as_str())
}

pub fn show(app: &mut SppyApp, ui: &mut egui::Ui, snap: &Snapshot) {
    let online = matches!(snap.connection, ConnState::Connected | ConnState::Reconnecting { .. });
    if !online {
        return;
    }
    let mut invite = Invite::of(app, snap);
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            room_buttons(app, ui, snap);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                who_and_where(app, ui, snap);
                if let Some(invite) = invite.take_if(|i| i.fits(app, ui)) {
                    invite.show(app, ui);
                }
            });
        });
    });
    // In a small window, or beside long names, a line of its own.
    if let Some(invite) = invite {
        ui.horizontal_wrapped(|ui| invite.show(app, ui));
    }
}

fn others_here(snap: &Snapshot) -> bool {
    let here = |room: &sppy_proto::RoomState| {
        room.participants.iter().any(|p| p.connected && Some(p.id) != snap.me)
    };
    snap.room.as_ref().is_some_and(here)
}

/// On the right: Settings, and out of the room.
fn room_buttons(app: &mut SppyApp, ui: &mut egui::Ui, snap: &Snapshot) {
    if ui.button("⚙").on_hover_text("Settings").clicked() {
        app.ui.settings_open = !app.ui.settings_open;
    }
    // No room yet: an attempt that is not answered. Giving it up leaves the own server to
    // those who are in it.
    if app.in_own_room() && snap.room.is_some() {
        if ui.button("Stop hosting").on_hover_text("Leave the room and stop your server").clicked()
        {
            if others_here(snap) {
                app.ui.confirm_stop_hosting = true;
            } else {
                app.stop_hosting();
            }
        }
    } else if ui.button("Disconnect").clicked() {
        app.send(UiCommand::Disconnect);
    }
    if !snap.player_open && ui.add(theme::primary("Open player")).clicked() {
        app.send(UiCommand::OpenPlayer);
    }
}

/// On the left: my nickname, the state of the connection, the room and how files reach me.
/// The nickname, the state and the room's name are cut to the room there is.
fn who_and_where(app: &mut SppyApp, ui: &mut egui::Ui, snap: &Snapshot) {
    let color = if snap.connection == ConnState::Connected { super::GREEN } else { super::YELLOW };
    ui.colored_label(color, "●");
    let room = snap.room.as_ref().and_then(room_name);
    let mut texts = ui.available_width();
    if app.host.is_none() {
        texts -= MODE_SWITCH_WIDTH;
    }
    let gap = ui.spacing().item_spacing.x;
    let each = (texts / if room.is_some() { 3.0 } else { 2.0 } - 2.0 * gap).max(0.0);
    let cut = |ui: &mut egui::Ui, text: egui::RichText| {
        ui.scope(|ui| {
            ui.set_max_width(each);
            ui.add(egui::Label::new(text).truncate());
        });
    };
    cut(ui, egui::RichText::new(&app.ui.nickname).strong());
    cut(ui, egui::RichText::new(state_text(&snap.connection)).color(theme::MUTED));
    if let Some(name) = room {
        ui.scope(|ui| {
            ui.set_max_width(each);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
            theme::pill(ui, format!("room {name}"), theme::ACCENT)
                .on_hover_text(format!("{name}: one of the rooms on this server"));
        });
    }
    mode_switch(app, ui, snap);
}

/// The room left for the Stream/Preload switch beside the texts.
const MODE_SWITCH_WIDTH: f32 = 160.0;

/// For the host: the invite link, and for a server running here where others reach it.
struct Invite {
    link: Option<String>,
    port: Option<u16>,
}

impl Invite {
    fn of(app: &SppyApp, snap: &Snapshot) -> Option<Invite> {
        let link = snap.invite_token.as_deref().and_then(|t| app.invite_link(t));
        let port = app.host.as_ref().filter(|_| app.in_own_room()).map(|h| h.local_addr.port());
        (link.is_some() || port.is_some()).then_some(Invite { link, port })
    }

    /// Whether all of it fits into what is left of the row. An address being typed never
    /// does: it comes with buttons, and with what is wrong with it.
    fn fits(&self, app: &SppyApp, ui: &egui::Ui) -> bool {
        if self.port.is_some() && app.ui.custom_host.is_some() {
            return false;
        }
        let text = |text: String| {
            let wrap = Some(egui::TextWrapMode::Extend);
            egui::WidgetText::from(text)
                .into_galley(ui, wrap, f32::INFINITY, egui::TextStyle::Button)
                .size()
                .x
        };
        let s = ui.spacing();
        let padding = 2.0 * s.button_padding.x;
        let mut width = 0.0;
        if let Some(port) = self.port {
            let (options, chosen) = app.invite_hosts();
            let address = options.get(chosen).map(|o| o.label()).unwrap_or_default();
            let list = text(address) + s.icon_spacing + s.icon_width + padding;
            width += text(hosting_text(port)) + list.max(s.combo_width) + 2.0 * s.item_spacing.x;
        }
        if self.link.is_some() {
            width += text(COPY_LINK.into()) + padding + s.item_spacing.x;
        }
        width <= ui.available_width()
    }

    fn show(self, app: &mut SppyApp, ui: &mut egui::Ui) {
        if let Some(port) = self.port {
            ui.label(egui::RichText::new(hosting_text(port)).color(theme::MUTED));
            invite_host_choice(app, ui);
        }
        if let Some(link) = self.link
            && ui.add(theme::primary(COPY_LINK)).on_hover_text(&link).clicked()
        {
            ui.ctx().copy_text(link);
        }
    }
}

const COPY_LINK: &str = "Copy invite link";

fn hosting_text(port: u16) -> String {
    format!("Hosting on :{port}")
}

/// When not in a room: the join form, as a card in the middle of the window.
pub fn join_card(app: &mut SppyApp, ui: &mut egui::Ui, snap: &Snapshot) {
    ui.add_space((ui.available_height() * 0.18).max(20.0));
    ui.vertical_centered(|ui| {
        ui.label(egui::RichText::new("sppy").size(30.0).strong().color(theme::ACCENT));
        ui.label(egui::RichText::new("Watch together, in sync").color(theme::MUTED));
        ui.add_space(14.0);
    });
    let width = 480.0_f32.min(ui.available_width() - 40.0);
    ui.vertical_centered(|ui| {
        egui::Frame::new()
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(egui::CornerRadius::same(12))
            .inner_margin(egui::Margin::same(20))
            .show(ui, |ui| {
                ui.set_width(width);
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    join_form(app, ui, snap)
                });
            });
    });
}

/// A list to pick another server from than the last one, which the form offers by itself.
fn earlier_servers_list(ui: &mut egui::Ui, servers: &[SavedServer]) -> Option<String> {
    if servers.len() < 2 {
        return None;
    }
    let text = egui::RichText::new("Earlier servers").small().color(theme::ACCENT);
    let button = egui::containers::menu::MenuButton::from_button(egui::Button::new(text).small());
    let (_, list) = button.ui(ui, |ui| {
        let named = earlier_servers(servers);
        let clicked = named.into_iter().find(|(name, _)| ui.button(name).clicked());
        clicked.map(|(_, address)| address.to_owned())
    });
    list.and_then(|list| list.inner)
}

fn join_form(app: &mut SppyApp, ui: &mut egui::Ui, snap: &Snapshot) {
    ui.set_width(ui.available_width());
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Join a room").heading().strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("⚙").on_hover_text("Settings").clicked() {
                app.ui.settings_open = !app.ui.settings_open;
            }
        });
    });
    ui.add_space(4.0);
    let mut picked = None;
    // Whether Enter was pressed in it.
    let mut field = |ui: &mut egui::Ui, label: &str, edit: egui::TextEdit, servers| {
        let label = ui.scope(|ui| {
            // No higher than its text: a small window has no room to spare.
            ui.spacing_mut().interact_size.y = 0.0;
            ui.spacing_mut().button_padding.y = 0.0;
            ui.horizontal(|ui| {
                let label = ui.label(egui::RichText::new(label).small().color(theme::MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    picked = picked.take().or(earlier_servers_list(ui, servers));
                });
                label
            })
        });
        let label = label.inner.inner;
        let edit = ui
            .add(edit.margin(egui::Margin::symmetric(8, 6)).desired_width(f32::INFINITY))
            .labelled_by(label.id);
        ui.add_space(4.0);
        edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
    };
    let address =
        egui::TextEdit::singleline(&mut app.ui.address).hint_text("sppys://host:8740/token#…");
    let mut enter = field(ui, "Invite link", address, &app.config.servers);
    let nickname = egui::TextEdit::singleline(&mut app.ui.nickname)
        .hint_text("How others see you")
        .char_limit(sppy_proto::MAX_NICKNAME_CHARS);
    enter |= field(ui, "Nickname", nickname, &[]);
    if let Some(address) = picked {
        app.ui.address = address;
    }
    let problem = nickname_problem(&app.ui.nickname);
    let nick_ok = !app.ui.nickname.trim().is_empty() && problem.is_none();
    if let Some(problem) = problem {
        ui.colored_label(super::RED, problem);
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let has_nick = nick_ok;
        let can_join = has_nick && !app.ui.address.trim().is_empty();
        let hosting = app.host.is_some();
        let connect =
            if hosting { egui::Button::new("Connect") } else { theme::primary("Connect") };
        if ui.add_enabled(can_join, connect).clicked() || (enter && can_join) {
            app.connect();
        }
        if hosting {
            if ui
                .add_enabled(has_nick, theme::primary("Back to my room"))
                .on_hover_text("Your server is still running")
                .clicked()
            {
                app.rejoin_own_room();
            }
            if ui
                .button("Stop hosting")
                .on_hover_text("Everyone in your room is disconnected")
                .clicked()
            {
                app.stop_hosting();
            }
        } else if ui
            .add_enabled(has_nick && !app.host_starting(), egui::Button::new("Become host"))
            .on_hover_text("Run the server here and invite others")
            .clicked()
        {
            app.become_host();
        }
    });
    if app.host.is_none() {
        ui.add_space(6.0);
        ui.horizontal(|ui| mode_switch(app, ui, snap));
    }
    if !matches!(snap.connection, ConnState::Idle) {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(state_text(&snap.connection)).color(theme::MUTED));
            if snap.connection == ConnState::Connecting && ui.button("Cancel").clicked() {
                app.send(UiCommand::Disconnect);
            }
        });
        super::updates::refused_as_older_offer(app, ui);
    }
    ui.add_space(6.0);
}

/// Confirmation before stopping the server while others are watching.
pub fn stop_hosting_dialog(app: &mut SppyApp, ctx: &egui::Context, snap: &Snapshot) {
    // The others may have left by themselves, or I another way.
    app.ui.confirm_stop_hosting &= app.in_own_room() && others_here(snap);
    if !app.ui.confirm_stop_hosting {
        return;
    }
    egui::Window::new("Stop hosting")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.label("Others are in your room. Stopping the server disconnects everyone.");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add(theme::primary("Stop hosting")).clicked() {
                    app.ui.confirm_stop_hosting = false;
                    app.stop_hosting();
                }
                if ui.button("Cancel").clicked() {
                    app.ui.confirm_stop_hosting = false;
                }
            });
        });
}

#[cfg(test)]
mod tests {
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};
    use sppy_client_core::api::UiCommand;

    use super::*;
    use crate::testing;

    fn type_into(app: &mut testing::TestApp, field: &str, text: &str) {
        let node = app.harness.get_by_role_and_label(Role::TextInput, field);
        node.focus();
        node.type_text(text);
        app.harness.run();
    }

    fn enabled(app: &testing::TestApp, button: &str) -> bool {
        !app.harness.get_by_role_and_label(Role::Button, button).accesskit_node().is_disabled()
    }

    /// The form takes no more than the server does, and says so about a longer one
    /// already in client.toml instead of letting the server refuse it.
    #[test]
    fn a_nickname_too_long_is_caught_by_the_form() {
        let mut app = testing::app(testing::config());
        type_into(&mut app, "Nickname", &"a".repeat(40));
        assert_eq!(app.harness.state().ui.nickname.chars().count(), 32);
        assert!(enabled(&app, "Become host"));

        let mut config = testing::config();
        config.nickname = "b".repeat(33);
        let app = testing::app(config);
        assert!(!enabled(&app, "Become host"));
        app.harness.get_by_label_contains("up to 32 characters");
    }

    /// A first run has no nickname saved: the host joins with the one typed.
    #[test]
    fn become_host_joins_with_the_nickname_typed() {
        let mut app = testing::app(testing::config());
        assert!(!enabled(&app, "Become host"), "no nickname yet");
        type_into(&mut app, "Nickname", "Jack");
        app.harness.get_by_role_and_label(Role::Button, "Become host").click();
        let nickname = app.wait_for("the host to join", |c| match c {
            UiCommand::BecomeHostConnect { nickname, .. } => Some(nickname.clone()),
            _ => None,
        });
        assert_eq!(nickname, "Jack");

        // Left the room: back to it takes a nickname too.
        app.harness.state_mut().ui.nickname.clear();
        app.harness.run();
        assert!(!enabled(&app, "Back to my room"));
        type_into(&mut app, "Nickname", "Sam");
        assert!(enabled(&app, "Back to my room"));
        app.harness.get_by_role_and_label(Role::Button, "Back to my room").click();
        app.harness.run();
        let sent = app.sent();
        assert!(
            sent.iter().any(
                |c| matches!(c, UiCommand::BecomeHostConnect { nickname, .. } if nickname == "Sam")
            ),
            "{sent:?}"
        );
    }

    /// On a server with several rooms, the room's name is in view (the main one goes
    /// without saying).
    #[test]
    fn the_room_is_named_unless_it_is_the_main_one() {
        use sppy_client_core::api::Snapshot;
        use sppy_proto::*;
        for (id, named) in [(RoomId("movies".into()), true), (RoomId::main(), false)] {
            let mut app = testing::app(testing::config());
            let room = RoomState {
                room_id: id,
                participants: vec![],
                control_mode: ControlMode::Everyone,
                lag_policy: LagPolicy::default(),
                ready_check: false,
                repeat: Repeat::Off,
                settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
            };
            let snap = Snapshot {
                connection: ConnState::Connected,
                room: Some(room),
                ..Snapshot::default()
            };
            app.ends.state.send(snap).unwrap();
            app.harness.run();
            assert_eq!(app.harness.query_by_label("room movies").is_some(), named);
        }
    }

    #[test]
    fn a_nickname_with_invisible_characters_is_caught_by_the_form() {
        assert_eq!(nickname_problem(""), None);
        assert_eq!(nickname_problem("Анна"), None);
        let problem = nickname_problem("host\u{200B}").unwrap();
        assert!(problem.contains("invisible"), "{problem}");
    }

    #[test]
    fn enter_joins_from_either_field_of_the_form() {
        for field in ["Invite link", "Nickname"] {
            let mut app = testing::app(testing::config());
            type_into(&mut app, "Invite link", "sppys://example.org/x");
            app.harness.key_press(egui::Key::Enter);
            app.harness.run();
            assert_eq!(app.sent(), [], "no nickname yet");
            type_into(&mut app, "Nickname", "Jack");
            app.harness.get_by_role_and_label(Role::TextInput, field).focus();
            app.harness.run();
            app.harness.key_press(egui::Key::Enter);
            app.harness.run();
            let sent = app.sent();
            assert!(matches!(sent[..], [UiCommand::Connect { .. }]), "{field}: {sent:?}");
        }
    }

    /// The form offers the last server next time: not a mistyped address or a dead link
    /// instead of the one that worked.
    #[test]
    fn a_server_is_remembered_once_it_let_one_in() {
        let mut config = testing::config();
        let good = "sppys://good.example/x";
        config.servers.push(sppy_client_core::config::SavedServer { address: good.into() });
        let mut app = testing::app(config);
        let remembered = |app: &testing::TestApp| -> Vec<String> {
            app.harness.state().config.servers.iter().map(|s| s.address.clone()).collect()
        };
        let try_join = |app: &mut testing::TestApp, address: &str| {
            app.harness.state_mut().ui.nickname = "Sam".into();
            app.harness.state_mut().ui.address = address.into();
            app.harness.state_mut().connect();
            app.show(Snapshot { connection: ConnState::Connecting, ..Snapshot::default() });
        };
        try_join(&mut app, "sppys://typo.example/x");
        assert_eq!(remembered(&app), [good]);
        assert_eq!(app.harness.state().config.nickname, "Sam", "that much is right");
        // Given up; the room of the own server is not the one that was typed.
        app.show(Snapshot::default());
        app.harness.get_by_role_and_label(Role::Button, "Become host").click();
        app.wait_for("the host to join", |c| {
            matches!(c, UiCommand::BecomeHostConnect { .. }).then_some(())
        });
        app.show(as_host("INVITE"));
        assert_eq!(remembered(&app), [good]);

        app.show(Snapshot::default());
        try_join(&mut app, "sppys://new.example/x");
        app.show(testing::in_room(1, "bob"));
        assert_eq!(remembered(&app), [good, "sppys://new.example/x"]);
    }

    /// The last one is in the field from the start; the others are picked from a list.
    #[test]
    fn an_earlier_server_is_picked_from_a_list() {
        let saved =
            |address: &str| sppy_client_core::config::SavedServer { address: address.into() };
        let mut config = testing::config();
        config.servers = vec![saved("sppys://last.example/x")];
        let connect = |app: &testing::TestApp| {
            app.harness.get_by_role_and_label(Role::Button, "Connect").rect()
        };
        let mut app = testing::app(config.clone());
        app.harness.set_size(egui::vec2(640.0, 420.0));
        app.harness.run();
        assert!(app.harness.query_by_label("Earlier servers").is_none(), "nothing to pick");
        let without = connect(&app);

        config.servers.insert(0, saved("sppys://first.example:9000/x"));
        let mut app = testing::app(config);
        app.harness.set_size(egui::vec2(640.0, 420.0));
        app.harness.run();
        assert_eq!(app.harness.state().ui.address, "sppys://last.example/x");
        assert_eq!(connect(&app), without, "a small window has no room for a higher form");
        let bar = app.harness.get_by_label_contains("protocol v").rect();
        assert!(without.bottom() < bar.top() - 10.0, "cut off: {without:?} {bar:?}");
        app.harness.get_by_label("Earlier servers").click();
        app.harness.run();
        app.harness.get_by_label("first.example:9000").click();
        app.harness.run();
        assert_eq!(app.harness.state().ui.address, "sppys://first.example:9000/x");
        assert!(app.harness.query_by_label("first.example:9000").is_none(), "the list is closed");
        assert_eq!(app.sent(), [], "joined only when asked to");
    }

    #[test]
    fn earlier_servers_with_the_same_address_are_told_apart() {
        let saved =
            ["sppys://a.example/first", "sppys://b.example:9000/T#pin", "sppys://a.example/second"];
        let saved = saved.map(|address| SavedServer { address: address.into() });
        let names: Vec<String> = earlier_servers(&saved).into_iter().map(|(n, _)| n).collect();
        let a = names[0].strip_suffix(" (…cond)").expect(&names[0]);
        assert!(a.starts_with("a.example"), "{names:?}");
        assert_eq!(names, [&format!("{a} (…cond)"), "b.example:9000", &format!("{a} (…irst)")]);
    }

    #[test]
    fn the_last_ten_servers_are_kept() {
        let mut app = testing::app(testing::config());
        for i in 0..12 {
            app.harness.state_mut().remember_server(&format!("sppys://{i}.example/T"));
        }
        let saved = &app.harness.state().config.servers;
        assert_eq!(saved.len(), 10);
        assert_eq!(saved[0].address, "sppys://2.example/T");
        assert_eq!(saved[9].address, "sppys://11.example/T");
    }

    /// The port is not free until the server before has stopped.
    #[test]
    fn become_host_works_right_after_stop_hosting() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut config = testing::config();
        config.nickname = "Jack".into();
        config.host.listen.set_port(port);
        let mut app = testing::app(config);
        let hosting =
            |c: &UiCommand| matches!(c, UiCommand::BecomeHostConnect { .. }).then_some(());
        app.harness.state_mut().become_host();
        app.wait_for("the host to join", hosting);
        app.harness.state_mut().stop_hosting();
        app.harness.state_mut().become_host();
        app.wait_for("the host to join again", hosting);
        assert_eq!(app.harness.state().ui.last_error, None);
    }

    /// It asks because others are there.
    #[test]
    fn the_question_about_stopping_goes_once_nobody_else_is_there() {
        let mut config = testing::config();
        config.nickname = "Jack".into();
        let mut app = testing::app(config);
        app.harness.state_mut().become_host();
        app.wait_for("the host to join", |c| {
            matches!(c, UiCommand::BecomeHostConnect { .. }).then_some(())
        });
        let question = "Others are in your room. Stopping the server disconnects everyone.";
        app.show(as_host("INVITE"));
        app.harness.get_by_label("Stop hosting").click();
        app.harness.run();
        app.harness.get_by_label(question);
        let mut alone = as_host("INVITE");
        alone.room.as_mut().unwrap().participants[1].connected = false;
        app.show(alone);
        assert!(app.harness.query_by_label(question).is_none());
        app.show(as_host("INVITE"));
        assert!(app.harness.query_by_label(question).is_none(), "asked only when clicked");
    }

    /// An address that does not answer: the attempt goes on until it is given up.
    #[test]
    fn a_connection_attempt_can_be_given_up() {
        let mut app = testing::app(testing::config());
        assert!(app.harness.query_by_role_and_label(Role::Button, "Cancel").is_none());
        app.show(Snapshot { connection: ConnState::Connecting, ..Snapshot::default() });
        app.harness.get_by_role_and_label(Role::Button, "Cancel").click();
        app.harness.run();
        assert_eq!(app.sent(), [UiCommand::Disconnect]);
    }

    /// The first tries failed, so it reconnects, with no room yet: giving that up is not
    /// stopping the own server, which others may be watching from.
    #[test]
    fn a_host_gives_up_an_attempt_without_stopping_the_server() {
        let mut app = testing::app(testing::config());
        type_into(&mut app, "Nickname", "Jack");
        app.harness.get_by_role_and_label(Role::Button, "Become host").click();
        app.wait_for("the host to join", |c| {
            matches!(c, UiCommand::BecomeHostConnect { .. }).then_some(())
        });
        let connection = ConnState::Reconnecting { attempt: 1, refused: None };
        app.show(Snapshot { connection, ..Snapshot::default() });
        assert!(app.harness.query_by_role_and_label(Role::Button, "Stop hosting").is_none());
        app.harness.get_by_role_and_label(Role::Button, "Disconnect").click();
        app.harness.run();
        assert_eq!(app.sent(), [UiCommand::Disconnect]);
        assert!(app.harness.state().host.is_some(), "the server runs on");
    }

    fn hosting(config: sppy_client_core::config::ClientConfig) -> testing::TestApp {
        let mut app = testing::app(config);
        app.harness.get_by_role_and_label(Role::Button, "Become host").click();
        app.wait_for("the host to join", |c| {
            matches!(c, UiCommand::BecomeHostConnect { .. }).then_some(())
        });
        app
    }

    /// In a room as its host, who alone gets the invite token.
    fn as_host(token: &str) -> Snapshot {
        Snapshot { is_host: true, invite_token: Some(token.into()), ..testing::in_room(1, "bob") }
    }

    fn copied(app: &mut testing::TestApp) -> String {
        app.harness.get_by_role_and_label(Role::Button, "Copy invite link").click();
        app.harness.step();
        let commands = &app.harness.output().platform_output.commands;
        commands
            .iter()
            .find_map(|c| match c {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            })
            .expect("copied")
    }

    /// Host of a server running elsewhere: its invite link has the address joined at. So it
    /// has with a server of one's own running besides.
    #[test]
    fn the_host_of_another_server_copies_its_invite_link() {
        for own_server in [false, true] {
            let mut config = testing::config();
            config.nickname = "Jack".into();
            let mut app = if own_server { hosting(config) } else { testing::app(config) };
            let link = "sppys://watch.example.org:9000/HOST-TOKEN#PIN";
            app.harness.state_mut().ui.address = link.into();
            app.harness.run();
            app.harness.get_by_role_and_label(Role::Button, "Connect").click();
            app.harness.run();
            app.show(as_host("INVITE"));
            assert_eq!(copied(&mut app), "sppys://watch.example.org:9000/INVITE#PIN");
        }
    }

    #[test]
    fn a_guest_has_no_invite_link_to_copy() {
        let mut app = testing::app(testing::config());
        app.show(testing::in_room(1, "bob"));
        assert!(app.harness.query_by_role_and_label(Role::Button, "Copy invite link").is_none());
    }

    /// It is ready to be typed into when it opens; then the keyboard goes where one clicks.
    #[test]
    fn the_field_for_another_address_does_not_keep_the_keyboard() {
        let mut config = testing::config();
        config.nickname = "Jack".into();
        let mut app = hosting(config);
        app.show(as_host("INVITE"));
        let lists = app.harness.get_all_by_role(Role::ComboBox);
        let top = lists.min_by(|a, b| a.rect().top().total_cmp(&b.rect().top()));
        top.expect("the addresses").click();
        app.harness.run();
        app.harness.get_by_label("Other address…").click();
        app.harness.run();
        app.harness.event(egui::Event::Text("box.example".into()));
        app.harness.run();
        let typed = |app: &testing::TestApp| app.harness.state().ui.custom_host.clone();
        assert_eq!(typed(&app).as_deref(), Some("box.example"));
        app.harness.get_by_role_and_label(Role::TextInput, "Message").click();
        app.harness.run();
        app.harness.event(egui::Event::Text("hello".into()));
        app.harness.run();
        assert_eq!(app.harness.state().ui.chat, "hello");
        assert_eq!(typed(&app).as_deref(), Some("box.example"), "still open");
        app.harness.get_by_role_and_label(Role::Button, "OK").click();
        app.harness.run();
        assert_eq!(app.harness.state().config.invite_host.as_deref(), Some("box.example"));
    }

    /// In line with my name when there is room for it, else in a row of its own.
    #[test]
    fn the_invite_link_shares_the_row_when_it_fits() {
        let mut config = testing::config();
        config.nickname = "Jack".into();
        config.host.public_address = Some("watch.example.net:8740".into());
        let mut app = hosting(config);
        for (width, one_row) in [(980.0, true), (640.0, false), (980.0, true)] {
            app.harness.set_size(egui::vec2(width, 420.0));
            app.show(Snapshot { player_open: true, ..as_host("INVITE") });
            let rect = |label: &str| app.harness.get_by_label(label).rect();
            let (copy, stop) = (rect("Copy invite link"), rect("Stop hosting"));
            assert_eq!(copy.y_range().contains(stop.center().y), one_row, "{width}: {copy:?}");
            assert!(!one_row || copy.right() < stop.left(), "{width}: {copy:?}, {stop:?}");
        }
        // An address being typed needs more room.
        app.harness.state_mut().ui.custom_host = Some("not an address".into());
        app.harness.run();
        let rect = |label: &str| app.harness.get_by_label(label).rect();
        assert!(rect("Copy invite link").top() > rect("Stop hosting").bottom());
    }

    /// The narrowest window, the longest nickname, a long address, the player closed.
    #[test]
    fn nothing_in_the_top_bar_overlaps() {
        let mut config = testing::config();
        config.nickname = "Bartholomew the Third of Notting".into();
        config.host.public_address = Some("watch-party.tailnet-1234.example.net:8740".into());
        let mut app = hosting(config);
        let connections =
            [ConnState::Connected, ConnState::Reconnecting { attempt: 12, refused: None }];
        for (connection, typed) in connections.iter().flat_map(|c| [(c, false), (c, true)]) {
            for width in [640.0, 800.0, 980.0] {
                app.harness.set_size(egui::vec2(width, 420.0));
                app.harness.state_mut().ui.custom_host = typed.then(|| "not an address".into());
                app.show(Snapshot { connection: connection.clone(), ..as_host("INVITE") });
                let mut names = vec![
                    "Bartholomew the Third of Notting".to_owned(),
                    state_text(connection),
                    "Open player".into(),
                    "Stop hosting".into(),
                    "Copy invite link".into(),
                ];
                names.extend(typed.then(|| "Cancel".into()));
                let mut rects: Vec<_> =
                    names.iter().map(|n| (n.clone(), app.harness.get_by_label(n).rect())).collect();
                let hosting = app.harness.get_by_label_contains("Hosting on");
                rects.push(("Hosting on".into(), hosting.rect()));
                for (i, (name, rect)) in rects.iter().enumerate() {
                    let window = egui::Rect::from_min_size(egui::Pos2::ZERO, [width, 420.0].into());
                    assert!(window.contains_rect(*rect), "{width}: {name} {rect:?}");
                    for (other, r) in &rects[i + 1..] {
                        let both = rect.intersect(*r);
                        assert!(!both.is_positive(), "{width}: {name} {rect:?}, {other} {r:?}");
                    }
                }
            }
        }
    }

    /// "Server unavailable" would send one looking for a fault that is not there.
    #[test]
    fn a_server_that_does_not_let_in_yet_is_not_called_unavailable() {
        let mut app = testing::app(testing::config());
        for (refused, told) in [
            (None, "Server unavailable"),
            (Some(ErrorCode::NicknameTaken), "nickname is taken"),
            (Some(ErrorCode::TooManyRequests), "server is busy"),
        ] {
            let connection = ConnState::Reconnecting { attempt: 3, refused };
            app.show(Snapshot { connection, ..Snapshot::default() });
            app.harness.get_by_label_contains(told);
            app.harness.get_by_label_contains("attempt 3");
        }
    }

    /// A guest in a room with the longest name, who has the Stream/Preload switch as well.
    #[test]
    fn a_long_room_name_leaves_the_top_bar_in_order() {
        let name = "a-room-with-the-longest-name-yes";
        assert_eq!(name.len(), 32);
        let mut config = testing::config();
        config.nickname = "Bartholomew the Third of Notting".into();
        let mut app = testing::app(config);
        for connection in
            [ConnState::Connected, ConnState::Reconnecting { attempt: 12, refused: None }]
        {
            for (width, player_open) in
                [640.0, 800.0, 980.0].into_iter().flat_map(|w| [(w, false), (w, true)])
            {
                app.harness.set_size(egui::vec2(width, 420.0));
                let mut snap = testing::in_room(1, "bob");
                snap.room.as_mut().unwrap().room_id = sppy_proto::RoomId(name.into());
                snap.connection = connection.clone();
                snap.player_open = player_open;
                app.show(snap);
                let mut row = vec![
                    "Bartholomew the Third of Notting".to_owned(),
                    state_text(&connection),
                    format!("room {name}"),
                    "Stream".into(),
                    "Preload".into(),
                ];
                row.extend((!player_open).then(|| "Open player".into()));
                row.push("Disconnect".into());
                let rects: Vec<_> =
                    row.iter().map(|n| app.harness.get_by_label(n).rect()).collect();
                for (i, pair) in rects.windows(2).enumerate() {
                    let ok = pair[0].right() <= pair[1].left();
                    assert!(ok, "{width}: {} {:?}, {} {:?}", row[i], pair[0], row[i + 1], pair[1]);
                }
                assert!(rects.last().unwrap().right() <= width);
            }
        }
    }
}

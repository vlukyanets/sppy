//! UI panels.

pub mod about;
pub mod chat;
pub mod connect;
pub mod host;
pub mod library;
pub mod numbers;
pub mod participants;
pub mod playlist;
pub mod settings;
pub mod theme;
pub mod updates;

use egui::Color32;
use sppy_client_core::api::{Snapshot, UiCommand};
use sppy_client_core::notice::waiting_line;

use crate::app::SppyApp;

pub const GREEN: Color32 = Color32::from_rgb(98, 200, 140);
pub const YELLOW: Color32 = Color32::from_rgb(232, 186, 82);
pub const RED: Color32 = Color32::from_rgb(232, 96, 96);

/// "sppy 0.2.0 · protocol v3": both sides of a room need the same protocol.
pub fn version_text() -> String {
    format!("sppy {} · protocol v{}", env!("CARGO_PKG_VERSION"), sppy_proto::PROTOCOL_VERSION)
}

/// Last error (red, dismissable) or last notice on the left, the version on the right.
pub fn status_line(app: &mut SppyApp, ui: &mut egui::Ui, _snap: &Snapshot) {
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(egui::RichText::new(version_text()).small().color(theme::MUTED));
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if let Some(err) = &app.ui.last_error {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                    if theme::icon(ui, "✕", "Dismiss") {
                        app.ui.last_error = None;
                    }
                } else if let Some(e) = app.ui.log.last_notice() {
                    ui.label(egui::RichText::new(e.display()).small().color(theme::MUTED));
                }
            });
        });
    });
}

/// Things that need attention: the player could not start, a link to an unknown site,
/// the room is waiting, the host has no media folders.
/// The "I'm ready" tick while a new item or a resume waits for everyone's Ready; the new
/// value when it was clicked.
fn ready_button(
    ui: &mut egui::Ui,
    room: &sppy_proto::RoomState,
    wait: &sppy_proto::Wait,
    me: Option<sppy_proto::ParticipantId>,
) -> Option<bool> {
    let me = room.participants.iter().find(|p| Some(p.id) == me)?;
    if !participants::waits_for_ready(room, Some(wait), me) {
        return None;
    }
    let mut ready = me.ready;
    let text = egui::RichText::new("I'm ready").strong();
    let changed = theme::tick(ui, &mut ready, text)
        .on_hover_text("The item starts once everyone has ticked it")
        .changed();
    changed.then_some(ready)
}

pub fn banners(app: &mut SppyApp, ui: &mut egui::Ui, snap: &Snapshot) {
    updates::banner(app, ui);
    if let Some(problem) = app.ui.player_problem.clone() {
        theme::callout(ui, RED, |ui| {
            ui.colored_label(RED, problem);
            ui.horizontal(|ui| {
                if ui.button("Open settings").clicked() {
                    app.ui.settings_open = true;
                }
                if ui.button("Try again").clicked() {
                    app.restart_player();
                }
            });
        });
    }
    if let Some(link) = app.ui.invite_received.clone() {
        let host = sppy_common::link::parse_address(&link).map(|a| a.host).unwrap_or_default();
        theme::callout(ui, theme::ACCENT, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "An invite link to {host} is waiting in the join form: leave this room to use it."
                ));
                if ui.button("Dismiss").clicked() {
                    app.ui.invite_received = None;
                }
            });
        });
    }
    if let Some(q) = &snap.link_question {
        theme::callout(ui, YELLOW, |ui| {
            ui.label(format!(
                "{} added a link to {}. Your player will connect to that site.",
                q.added_by, q.site
            ));
            ui.horizontal_wrapped(|ui| {
                if ui.add(theme::primary("Play")).on_hover_text("Open this link once").clicked() {
                    app.send(UiCommand::AllowLink(q.item_id));
                }
                if ui
                    .button(format!("Always allow {}", q.site))
                    .on_hover_text("Open links to this site without asking (Settings)")
                    .clicked()
                {
                    app.trust_site(&q.site);
                }
                if ui.button("Skip").on_hover_text("The room goes on without you").clicked() {
                    app.send(UiCommand::SkipLink(q.item_id));
                }
            });
        });
    }
    if let (Some(room), Some(wait)) = (&snap.room, snap.playback.as_ref().and_then(|p| p.wait())) {
        theme::callout(ui, YELLOW, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(waiting_line(wait, room, &snap.progress, snap.me));
                if let Some(ready) = ready_button(ui, room, wait, snap.me) {
                    app.send(UiCommand::SetReady(ready));
                }
                if !snap.can_control() {
                    return;
                }
                if ui
                    .button("Start without them")
                    .on_hover_text("This once: the next time the room waits again")
                    .clicked()
                {
                    app.send(UiCommand::StartWithoutWaiting);
                }
            });
            if !snap.can_control() {
                return;
            }
            // A line and an id for each: when someone drops out of the list, the button that
            // moves under the pointer must not take the click meant for theirs.
            for p in participants::may_go_on_without(room, wait, snap.me) {
                let text = format!("Don't wait for {}", p.nickname);
                let button = ui
                    .push_id(p.id, |ui| ui.add(egui::Button::new(text).truncate()))
                    .inner
                    .on_hover_text("Until you tick \"The room waits for them\" in their menu");
                if button.clicked() {
                    app.send(UiCommand::SetWait(p.id, false));
                }
            }
        });
    }
    if let Some(hint) = &snap.delay_hint {
        theme::callout(ui, YELLOW, |ui| {
            ui.label(format!(
                "{} keeps delaying the room. Go on without waiting for them?",
                hint.nickname
            ));
            ui.push_id(hint.participant_id, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Don't wait").clicked() {
                        app.send(UiCommand::SetWait(hint.participant_id, false));
                    }
                    if ui.button("Keep waiting").clicked() {
                        app.send(UiCommand::DismissDelayHint);
                    }
                })
            });
        });
    }
    if app.host.is_some() && app.config.host.media.is_empty() {
        theme::callout(ui, theme::ACCENT, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Nothing is shared yet: add a folder in Settings → My media folders.");
                if ui.button("Open settings").clicked() {
                    app.ui.settings_open = true;
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use sppy_proto::*;

    /// The waiting line of a new item, as `me` (participant 1) sees it with someone else
    /// in the room.
    fn waiting(ready_check: bool, reason: WaitReason, ready: bool) -> Harness<'static, Vec<bool>> {
        waiting_with(ready_check, reason, ready, true, true)
    }

    fn waiting_with(
        ready_check: bool,
        reason: WaitReason,
        ready: bool,
        other_connected: bool,
        me_waited_for: bool,
    ) -> Harness<'static, Vec<bool>> {
        let me = Participant {
            id: ParticipantId(1),
            nickname: "me".into(),
            is_host: false,
            can_control: false,
            waited_for: true,
            connected: true,
            status: PlayerReport::Ready,
            ready,
        };
        let other = Participant {
            id: ParticipantId(2),
            nickname: "ann".into(),
            connected: other_connected,
            ready: false,
            ..me.clone()
        };
        let room = RoomState {
            room_id: RoomId::main(),
            participants: vec![me, other],
            control_mode: ControlMode::Everyone,
            lag_policy: LagPolicy::default(),
            ready_check,
            repeat: Repeat::Off,
            settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
        };
        let waited = if me_waited_for { ParticipantId(1) } else { ParticipantId(2) };
        let wait = Wait { reason, waiting_for: vec![waited], then_play: true };
        let mut h = Harness::builder().with_size([300.0, 60.0]).build_ui_state(
            move |ui, pressed: &mut Vec<bool>| {
                super::theme::apply(ui.ctx());
                pressed.extend(super::ready_button(ui, &room, &wait, Some(ParticipantId(1))));
            },
            Vec::new(),
        );
        h.run();
        h
    }

    #[test]
    fn ready_is_ticked_and_taken_back() {
        for ready in [false, true] {
            let mut h = waiting(true, WaitReason::ItemStart, ready);
            h.get_by_role_and_label(Role::CheckBox, "I'm ready").click();
            h.run();
            assert_eq!(h.state(), &[!ready]);
        }
    }

    #[test]
    fn no_ready_tick_without_the_check_or_for_a_stall() {
        for (check, reason) in [(false, WaitReason::ItemStart), (true, WaitReason::Stalled)] {
            let h = waiting(check, reason, false);
            assert_eq!(h.query_all_by_role(Role::CheckBox).count(), 0, "{check} {reason:?}");
        }
    }

    /// Alone in the room the item starts once loaded: nothing to tick.
    #[test]
    fn no_ready_tick_when_alone() {
        let h = waiting_with(true, WaitReason::ItemStart, false, false, true);
        assert_eq!(h.query_all_by_role(Role::CheckBox).count(), 0);
    }

    /// The start does not wait for me (my player is closed, say): nothing to tick.
    #[test]
    fn no_ready_tick_when_the_start_does_not_wait_for_me() {
        let h = waiting_with(true, WaitReason::ItemStart, false, true, false);
        assert_eq!(h.query_all_by_role(Role::CheckBox).count(), 0);
    }

    #[test]
    fn version_text_names_the_app_and_the_protocol() {
        let t = super::version_text();
        assert!(t.starts_with(&format!("sppy {}", env!("CARGO_PKG_VERSION"))), "{t}");
        assert!(t.ends_with(&format!("protocol v{}", sppy_proto::PROTOCOL_VERSION)), "{t}");
    }
}

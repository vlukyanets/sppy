//! Participants: colored status, delivery, sync indicator; host actions in a menu.

use sppy_client_core::api::{Snapshot, UiCommand};
use sppy_proto::{ControlMode, Delivery, MediaStatus, Participant, RoomState, Wait};

use super::{GREEN, RED, YELLOW, theme};
use crate::app::SppyApp;

/// A word for the status pill, its colour, and the details behind it (shown on hover).
pub fn status_text(s: &MediaStatus) -> (&'static str, egui::Color32, Option<&str>) {
    let gray = egui::Color32::GRAY;
    match s {
        MediaStatus::Loading => ("loading", gray, None),
        MediaStatus::Ready { .. } => ("loaded", GREEN, None),
        MediaStatus::Stalled => ("buffering", YELLOW, None),
        MediaStatus::Failed { message } => ("failed", RED, Some(message.as_str())),
        MediaStatus::PlayerClosed => ("player closed", RED, None),
    }
}

/// `±20 ms`, colored by how far the participant is from the room: green inside the dead
/// band, where sppy corrects nothing.
pub fn sync_text(drift_ms: i64, dead_band_ms: u64) -> (String, egui::Color32) {
    let abs = drift_ms.unsigned_abs();
    let color = if abs <= dead_band_ms {
        GREEN
    } else if abs < 500 {
        YELLOW
    } else {
        RED
    };
    let text = if abs < 1000 {
        format!("{drift_ms:+} ms")
    } else {
        format!("{:+.1} s", drift_ms as f64 / 1000.0)
    };
    (text, color)
}

/// Whether the start of the item waits for `p` to press Ready: the room's ready check
/// counts (it is on, and there is someone else to wait for), and the start waits for them.
pub fn waits_for_ready(room: &RoomState, wait: Option<&Wait>, p: &Participant) -> bool {
    room.ready_needed()
        && wait.is_some_and(|w| w.reason.wants_ready() && w.waiting_for.contains(&p.id))
        && p.takes_part()
}

/// Whether someone is ready, shown only while it matters ([`waits_for_ready`]).
pub fn ready_pill(waits_for_ready: bool, ready: bool) -> Option<(&'static str, egui::Color32)> {
    match (waits_for_ready, ready) {
        (false, _) => None,
        (true, true) => Some(("ready", GREEN)),
        (true, false) => Some(("not ready", theme::MUTED)),
    }
}

pub fn show(app: &mut SppyApp, ui: &mut egui::Ui, snap: &Snapshot) {
    let Some(room) = &snap.room else { return };
    let playing = snap.playback.as_ref().is_some_and(|p| p.is_playing());
    let wait = snap.playback.as_ref().and_then(|p| p.wait());
    for p in &room.participants {
        let id = ui.scope_id().with(("participant", p.id));
        theme::row(ui, id, false, |ui, _| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    let (dot, color) =
                        if p.connected { ("●", GREEN) } else { ("○", theme::MUTED) };
                    ui.colored_label(color, dot).on_hover_text(if p.connected {
                        "connected"
                    } else {
                        "disconnected"
                    });
                    let mut name = egui::RichText::new(&p.nickname).strong();
                    if !p.connected {
                        name = name.color(theme::MUTED);
                    }
                    ui.add(egui::Label::new(name).truncate());
                    if Some(p.id) == snap.me {
                        ui.label(egui::RichText::new("you").small().color(theme::MUTED));
                    }
                    if p.is_host {
                        theme::pill(ui, "host", theme::ACCENT);
                    } else if p.can_control && room.control_mode == ControlMode::Selected {
                        theme::pill(ui, "control", theme::ACCENT);
                    }
                    if snap.is_host && !p.is_host {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.menu_button("⋯", |ui| {
                                if room.control_mode == ControlMode::Selected {
                                    let mut allowed = p.can_control;
                                    if ui.checkbox(&mut allowed, "May control playback").changed() {
                                        app.send(UiCommand::SetCanControl(p.id, allowed));
                                    }
                                }
                                if ui.button("Remove from the room…").clicked() {
                                    app.ui.confirm_kick = Some((p.id, p.nickname.clone()));
                                    ui.close();
                                }
                            });
                        });
                    }
                });
                // Second line: what their player is doing.
                ui.horizontal_wrapped(|ui| {
                    ui.add_space(18.0);
                    let (status, color, details) = status_text(&p.status);
                    let pill = theme::pill(ui, status, color);
                    if let Some(details) = details {
                        pill.on_hover_text(details);
                    }
                    if let Some((text, color)) = ready_pill(waits_for_ready(room, wait, p), p.ready)
                    {
                        theme::pill(ui, text, color);
                    }
                    let entry = snap.progress.get(&p.id);
                    match entry.map(|e| &e.delivery) {
                        Some(Delivery::Download { bytes, total })
                            if *total > 0 && bytes < total =>
                        {
                            ui.add(
                                egui::ProgressBar::new(*bytes as f32 / *total as f32)
                                    .desired_width(60.0)
                                    .desired_height(8.0)
                                    .fill(theme::ACCENT),
                            )
                            .on_hover_text("Downloading");
                        }
                        Some(Delivery::Stream) => {
                            ui.label(egui::RichText::new("stream").small().color(theme::MUTED));
                        }
                        Some(Delivery::Local | Delivery::Download { .. }) => {
                            ui.label(egui::RichText::new("local").small().color(theme::MUTED));
                        }
                        None => {}
                    }
                    if playing && let Some(d) = entry.and_then(|e| e.drift_ms) {
                        let (text, color) = sync_text(d, app.config.advanced.dead_band_ms);
                        ui.label(egui::RichText::new(text).small().monospace().color(color))
                            .on_hover_text("Distance from the room position");
                    }
                });
            });
        });
    }
}

/// Confirmation before removing someone from the room.
pub fn kick_dialog(app: &mut SppyApp, ctx: &egui::Context) {
    let Some((pid, name)) = app.ui.confirm_kick.clone() else { return };
    egui::Window::new("Remove participant").collapsible(false).resizable(false).show(ctx, |ui| {
        ui.label(format!("Remove {name} from the room?"));
        ui.checkbox(&mut app.ui.kick_new_link, "Also change the invite link").on_hover_text(
            "Otherwise they can come back with the link they have. Those in the room stay; \
                 others need the new link.",
        );
        ui.horizontal(|ui| {
            if ui.button("Remove").clicked() {
                app.send(UiCommand::Kick(pid));
                if app.ui.kick_new_link {
                    app.send(UiCommand::RotateInvite);
                }
                app.ui.confirm_kick = None;
            }
            if ui.button("Cancel").clicked() {
                app.ui.confirm_kick = None;
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A long failure message would push the rest of the line around: it goes into the
    /// hover text, the pill says only "failed".
    #[test]
    fn failure_details_stay_out_of_the_pill() {
        let failed = MediaStatus::Failed { message: "mpv could not open the media".into() };
        assert_eq!(status_text(&failed), ("failed", RED, Some("mpv could not open the media")));
        assert_eq!(status_text(&MediaStatus::Loading).2, None);
    }

    /// "ready" is what Start on Ready asks for; a loaded file is "loaded", so the two pills
    /// next to a name cannot be mistaken for each other.
    #[test]
    fn a_loaded_file_is_not_called_ready() {
        let loaded = MediaStatus::Ready { duration_ms: None, title: None };
        assert_eq!(status_text(&loaded), ("loaded", GREEN, None));
    }

    /// A kicked participant still has the invite link: the host can change it at once.
    #[test]
    fn a_kick_can_also_change_the_invite_link() {
        use egui::accesskit::Role;
        use egui_kittest::kittest::Queryable;
        use sppy_proto::ParticipantId;
        for new_link in [false, true] {
            let mut app = crate::testing::app(crate::testing::config());
            app.harness.state_mut().ui.confirm_kick = Some((ParticipantId(2), "bob".into()));
            app.harness.run();
            if new_link {
                app.harness
                    .get_by_role_and_label(Role::CheckBox, "Also change the invite link")
                    .click();
                app.harness.run();
            }
            app.harness.get_by_role_and_label(Role::Button, "Remove").click();
            app.harness.run();
            let sent = app.sent();
            assert!(sent.contains(&UiCommand::Kick(ParticipantId(2))), "{sent:?}");
            assert_eq!(sent.contains(&UiCommand::RotateInvite), new_link, "{sent:?}");
        }
    }

    #[test]
    fn sync_indicator_colors_and_format() {
        assert_eq!(sync_text(-20, 100), ("-20 ms".into(), GREEN));
        // Inside the dead band nothing gets corrected, so it counts as in sync.
        assert_eq!(sync_text(-90, 100), ("-90 ms".into(), GREEN));
        assert_eq!(sync_text(120, 100), ("+120 ms".into(), YELLOW));
        assert_eq!(sync_text(-2_500, 100), ("-2.5 s".into(), RED));
    }

    #[test]
    fn ready_shows_only_while_the_room_asks_for_it() {
        assert_eq!(ready_pill(false, true), None);
        assert_eq!(ready_pill(true, true), Some(("ready", GREEN)));
        assert_eq!(ready_pill(true, false), Some(("not ready", theme::MUTED)));
    }

    /// Ready is about the start of an item: the pills show only while a start waits for
    /// it, and nobody's row has a tick to take it back while watching. Whose player is
    /// closed is not waited for: no pill.
    #[test]
    fn ready_is_shown_only_while_a_start_waits() {
        use egui::accesskit::Role;
        use egui_kittest::kittest::Queryable;
        use sppy_client_core::api::{ConnState, Snapshot};
        use sppy_proto::*;
        let me = Participant {
            id: ParticipantId(1),
            nickname: "me".into(),
            is_host: false,
            can_control: false,
            connected: true,
            status: MediaStatus::Ready { duration_ms: None, title: None },
            ready: true,
        };
        let ann = Participant {
            id: ParticipantId(2),
            nickname: "ann".into(),
            ready: false,
            ..me.clone()
        };
        let closed =
            Participant { id: ParticipantId(3), status: MediaStatus::PlayerClosed, ..ann.clone() };
        let room = RoomState {
            room_id: RoomId::main(),
            participants: vec![me, ann, closed],
            control_mode: ControlMode::Everyone,
            lag_policy: LagPolicy::default(),
            ready_check: true,
            repeat: Repeat::Off,
            settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
        };
        for (stage, shown) in [
            (Stage::Playing, false),
            (
                Stage::Waiting(Wait {
                    reason: WaitReason::Stalled,
                    waiting_for: vec![],
                    then_play: true,
                }),
                false,
            ),
            (
                Stage::Waiting(Wait {
                    reason: WaitReason::ItemStart,
                    waiting_for: vec![ParticipantId(1), ParticipantId(2), ParticipantId(3)],
                    then_play: true,
                }),
                true,
            ),
        ] {
            let mut app = crate::testing::app(crate::testing::config());
            let playback = PlaybackState {
                run: RunId(1),
                item_id: Some(ItemId(1)),
                stage: stage.clone(),
                position_ms: 0,
                at_server_ms: 0,
                speed: 1.0,
                cause: None,
            };
            let snap = Snapshot {
                connection: ConnState::Connected,
                me: Some(ParticipantId(1)),
                room: Some(room.clone()),
                playback: Some(playback),
                ..Snapshot::default()
            };
            app.ends.state.send(snap).unwrap();
            app.harness.run();
            let h = &app.harness;
            let not_ready = h.query_all_by_label("not ready").count();
            assert_eq!(not_ready, usize::from(shown), "ann only, {stage:?}");
            assert_eq!(h.query_by_label("ready").is_some(), shown, "me, {stage:?}");
            assert!(h.query_by_role_and_label(Role::CheckBox, "ready").is_none(), "{stage:?}");
        }
    }
}

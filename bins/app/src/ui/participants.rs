//! Participants: colored status, delivery, sync indicator; host actions in a menu.

use sppy_client_core::api::{Snapshot, UiCommand};
use sppy_proto::{
    ControlMode, Delivery, Participant, ParticipantId, PlayerReport, RoomState, Wait,
};

use super::{GREEN, RED, YELLOW, theme};
use crate::app::SppyApp;

/// A word for the status pill, its colour, and the details behind it (shown on hover).
pub fn status_text(s: &PlayerReport) -> (&'static str, egui::Color32, Option<&str>) {
    let gray = egui::Color32::GRAY;
    match s {
        PlayerReport::Loading => ("loading", gray, None),
        PlayerReport::Ready | PlayerReport::Ended => ("loaded", GREEN, None),
        PlayerReport::Stalled => ("buffering", YELLOW, None),
        PlayerReport::Failed { message } => ("failed", RED, Some(message.as_str())),
        PlayerReport::Closed => ("player closed", RED, None),
    }
}

/// The status pill of `p`: whoever the room has stopped for is catching up, although their
/// player may say that it lacks data, or that it is ready.
fn pill_text<'a>(
    p: &'a Participant,
    laggards: &[ParticipantId],
) -> (&'static str, egui::Color32, Option<&'a str>) {
    match p.status {
        PlayerReport::Ready | PlayerReport::Stalled if laggards.contains(&p.id) => {
            ("catching up", YELLOW, None)
        }
        _ => status_text(&p.status),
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

/// Whom the wait is for right now and may be left out of it: they count, are not ready, and
/// are neither a host (always waited for) nor me.
pub fn may_go_on_without<'a>(
    room: &'a RoomState,
    wait: &Wait,
    me: Option<ParticipantId>,
) -> Vec<&'a Participant> {
    let holds_up = |p: &&Participant| {
        wait.waiting_for.contains(&p.id)
            && p.takes_part()
            && (!p.status.is_ready() || (waits_for_ready(room, Some(wait), p) && !p.ready))
    };
    room.participants.iter().filter(holds_up).filter(|p| !p.is_host && Some(p.id) != me).collect()
}

/// Whether someone is ready, shown only while it matters ([`waits_for_ready`]).
pub fn ready_pill(waits_for_ready: bool, ready: bool) -> Option<(&'static str, egui::Color32)> {
    match (waits_for_ready, ready) {
        (false, _) => None,
        (true, true) => Some(("ready", GREEN)),
        (true, false) => Some(("not ready", theme::MUTED)),
    }
}

/// Kept free for the menu at the end of a row, whatever the name.
const MENU_WIDTH: f32 = 40.0;
/// And for the "control" pill before it.
const CONTROL_WIDTH: f32 = 56.0;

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
                    // A host is always waited for and cannot be removed.
                    let menu = snap.can_control() && !p.is_host && Some(p.id) != snap.me;
                    let control =
                        !p.is_host && p.can_control && room.control_mode == ControlMode::Selected;
                    ui.scope(|ui| {
                        let menu = if menu { MENU_WIDTH } else { 0.0 };
                        let control = if control { CONTROL_WIDTH } else { 0.0 };
                        ui.set_max_width(ui.available_width() - menu - control);
                        ui.add(egui::Label::new(name).truncate());
                    });
                    if Some(p.id) == snap.me {
                        ui.label(egui::RichText::new("you").small().color(theme::MUTED));
                    }
                    if p.is_host {
                        theme::pill(ui, "host", theme::ACCENT);
                    } else if control {
                        theme::pill(ui, "control", theme::ACCENT);
                    }
                    if menu {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(snap.connected(), |ui| {
                                ui.menu_button("⋯", |ui| {
                                    if !snap.connected() {
                                        ui.disable();
                                    }
                                    let mut wait = p.waited_for;
                                    if theme::tick(ui, &mut wait, "The room waits for them")
                                        .on_hover_text(
                                            "Unticked, the room starts and plays on without \
                                         waiting for their player",
                                        )
                                        .changed()
                                    {
                                        app.send(UiCommand::SetWait(p.id, wait));
                                    }
                                    if !snap.is_host {
                                        return;
                                    }
                                    if room.control_mode == ControlMode::Selected {
                                        let mut allowed = p.can_control;
                                        if theme::tick(ui, &mut allowed, "May control playback")
                                            .changed()
                                        {
                                            app.send(UiCommand::SetCanControl(p.id, allowed));
                                        }
                                    }
                                    if ui.button("Remove from the room…").clicked() {
                                        app.ui.confirm_kick = Some((p.id, p.nickname.clone()));
                                        ui.close();
                                    }
                                });
                            });
                        });
                    }
                });
                // Second line: what their player is doing.
                ui.horizontal_wrapped(|ui| {
                    ui.add_space(18.0);
                    let (status, color, details) = pill_text(p, &snap.laggards);
                    let pill = theme::pill(ui, status, color);
                    if let Some(details) = details {
                        pill.on_hover_text(details);
                    }
                    if let Some((text, color)) = ready_pill(waits_for_ready(room, wait, p), p.ready)
                    {
                        theme::pill(ui, text, color);
                    }
                    if !p.waited_for {
                        theme::pill(ui, "not waited for", theme::MUTED)
                            .on_hover_text("The room starts and plays on without them");
                    }
                    let entry = snap.progress.get(&p.id);
                    match entry.map(|e| &e.delivery) {
                        Some(d) if let Some(percent) = d.download_percent() => {
                            ui.add(
                                egui::ProgressBar::new(f32::from(percent) / 100.0)
                                    .desired_width(60.0)
                                    .desired_height(8.0)
                                    .fill(theme::ACCENT),
                            )
                            .on_hover_text(format!("Downloading: {percent}%"));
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

/// Confirmation before removing someone from the room, for as long as they are in it: the
/// same id may be someone else's in the next room.
pub fn kick_dialog(app: &mut SppyApp, ctx: &egui::Context, snap: &Snapshot) {
    let Some((pid, name)) = app.ui.confirm_kick.clone() else { return };
    let here = snap
        .room
        .as_ref()
        .is_some_and(|r| r.participants.iter().any(|p| p.id == pid && p.nickname == name));
    if !here {
        app.ui.confirm_kick = None;
        return;
    }
    egui::Window::new("Remove participant").collapsible(false).resizable(false).show(ctx, |ui| {
        ui.label(format!("Remove {name} from the room?"));
        ui.checkbox(&mut app.ui.kick_new_link, "Also change the invite link").on_hover_text(
            "Otherwise they can come back with the link they have. Those in the room stay; \
                 others need the new link.",
        );
        ui.horizontal(|ui| {
            if ui.add_enabled(snap.connected(), egui::Button::new("Remove")).clicked() {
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
        let failed = PlayerReport::Failed { message: "mpv could not open the media".into() };
        assert_eq!(status_text(&failed), ("failed", RED, Some("mpv could not open the media")));
        assert_eq!(status_text(&PlayerReport::Loading).2, None);
    }

    /// A kicked participant still has the invite link: the host can change it at once.
    #[test]
    fn a_kick_can_also_change_the_invite_link() {
        use egui::accesskit::Role;
        use egui_kittest::kittest::Queryable;
        use sppy_proto::ParticipantId;
        for new_link in [false, true] {
            let mut app = crate::testing::app(crate::testing::config());
            app.show(crate::testing::in_room(1, "bob"));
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

    /// "Remove bob?" is about bob: someone else may have the same id in the next room, or
    /// after the server restarted.
    #[test]
    fn the_question_to_remove_someone_ends_with_them() {
        use egui::accesskit::Role;
        use egui_kittest::kittest::Queryable;
        use sppy_proto::ParticipantId;
        let mut app = crate::testing::app(crate::testing::config());
        app.show(crate::testing::in_room(1, "bob"));
        app.harness.state_mut().ui.confirm_kick = Some((ParticipantId(2), "bob".into()));
        app.harness.run();
        app.harness.get_by_role_and_label(Role::Button, "Remove");
        app.show(crate::testing::in_room(1, "ann"));
        assert!(app.harness.query_by_role_and_label(Role::Button, "Remove").is_none());
        app.show(crate::testing::in_room(1, "bob"));
        assert!(app.harness.query_by_role_and_label(Role::Button, "Remove").is_none(), "is over");
    }

    #[test]
    fn sync_indicator_colors_and_format() {
        assert_eq!(sync_text(-20, 100), ("-20 ms".into(), GREEN));
        // Inside the dead band nothing gets corrected, so it counts as in sync.
        assert_eq!(sync_text(-90, 100), ("-90 ms".into(), GREEN));
        assert_eq!(sync_text(120, 100), ("+120 ms".into(), YELLOW));
        assert_eq!(sync_text(-2_500, 100), ("-2.5 s".into(), RED));
    }

    /// Ready is about the start of an item: the pills show only while a start waits for
    /// it, and nobody's row has a tick to take it back while watching. Whose player is
    /// closed is not waited for: no pill. A loaded file is "loaded", never "ready", so the
    /// two pills next to a name cannot be mistaken for each other.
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
            waited_for: true,
            connected: true,
            status: PlayerReport::Ready,
            ready: true,
        };
        let ann = Participant {
            id: ParticipantId(2),
            nickname: "ann".into(),
            ready: false,
            ..me.clone()
        };
        let closed =
            Participant { id: ParticipantId(3), status: PlayerReport::Closed, ..ann.clone() };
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

    mod going_on_without {
        use egui::accesskit::Role;
        use egui_kittest::kittest::Queryable;
        use sppy_client_core::api::{ConnState, DelayHint, Snapshot};
        use sppy_proto::*;

        use super::super::*;
        use crate::testing::TestApp;

        const LONG: &str = "Bartholomew the Third of Nottingham";

        /// The room has stopped for ann, whose client has just said so.
        #[test]
        fn whoever_the_room_stopped_for_is_catching_up() {
            use egui_kittest::kittest::Queryable;
            let mut snap = waiting("ann");
            let room = snap.room.as_mut().unwrap();
            room.participants[3].status = PlayerReport::Stalled;
            snap.laggards = vec![ParticipantId(4)];
            let app = shown(snap);
            app.harness.get_by_label("catching up");
            assert!(app.harness.query_by_label("buffering").is_none());
        }

        /// The host (1), me (2) in a room everyone controls, bob (3), who has the item, and
        /// `ann` (4), whom its start waits for.
        fn waiting(ann: &str) -> Snapshot {
            let person = |id, nickname: &str, status| Participant {
                id: ParticipantId(id),
                nickname: nickname.into(),
                is_host: id == 1,
                can_control: false,
                waited_for: true,
                connected: true,
                status,
                ready: false,
            };
            let participants = vec![
                person(1, "hal", PlayerReport::Loading),
                person(2, "me", PlayerReport::Loading),
                person(3, "bob", PlayerReport::Ready),
                person(4, ann, PlayerReport::Loading),
            ];
            let waiting_for = participants.iter().map(|p| p.id).collect();
            Snapshot {
                connection: ConnState::Connected,
                me: Some(ParticipantId(2)),
                room: Some(RoomState {
                    room_id: RoomId::main(),
                    participants,
                    control_mode: ControlMode::Everyone,
                    lag_policy: LagPolicy::default(),
                    ready_check: false,
                    repeat: Repeat::Off,
                    settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
                }),
                playback: Some(PlaybackState {
                    run: RunId(1),
                    item_id: Some(ItemId(1)),
                    stage: Stage::Waiting(Wait {
                        reason: WaitReason::ItemStart,
                        waiting_for,
                        then_play: true,
                    }),
                    position_ms: 0,
                    at_server_ms: 0,
                    speed: 1.0,
                    cause: None,
                }),
                ..Snapshot::default()
            }
        }

        fn shown(snap: Snapshot) -> TestApp {
            let mut app = crate::testing::app(crate::testing::config());
            app.ends.state.send(snap).unwrap();
            app.harness.run();
            app
        }

        fn click(app: &mut TestApp, role: Role, label: &str) -> Vec<UiCommand> {
            app.harness.get_by_role_and_label(role, label).click();
            app.harness.run();
            app.sent()
        }

        #[test]
        fn whoever_controls_can_go_on_without_those_who_hold_the_start_up() {
            let mut app = shown(waiting("ann"));
            // Not for the host, for me or for whoever is ready.
            assert_eq!(app.harness.query_all_by_label_contains("Don't wait for").count(), 1);
            let sent = click(&mut app, Role::Button, "Don't wait for ann");
            assert_eq!(sent, [UiCommand::SetWait(ParticipantId(4), false)]);
            let sent = click(&mut app, Role::Button, "Start without them");
            assert_eq!(sent, [UiCommand::StartWithoutWaiting]);
        }

        #[test]
        fn the_hint_asks_and_takes_either_answer() {
            let hint = DelayHint { participant_id: ParticipantId(4), nickname: "ann".into() };
            let mut app = shown(Snapshot { delay_hint: Some(hint), ..waiting("ann") });
            app.harness
                .get_by_label("ann keeps delaying the room. Go on without waiting for them?");
            let sent = click(&mut app, Role::Button, "Don't wait");
            assert_eq!(sent, [UiCommand::SetWait(ParticipantId(4), false)]);
            let sent = click(&mut app, Role::Button, "Keep waiting");
            assert_eq!(sent, [UiCommand::DismissDelayHint]);
        }

        #[test]
        fn the_menu_shows_the_mark_and_takes_it_back() {
            let mut snap = waiting("ann");
            snap.room.as_mut().unwrap().participants[3].waited_for = false;
            let mut app = shown(snap);
            app.harness.get_by_label("not waited for");
            // Of bob and ann: hosts have none, nor have I.
            let menus: Vec<_> = app.harness.get_all_by_label("⋯").collect();
            assert_eq!(menus.len(), 2);
            menus[1].click();
            app.harness.run();
            assert!(app.harness.query_by_label_contains("Remove from").is_none(), "for hosts");
            let sent = click(&mut app, Role::CheckBox, "The room waits for them");
            assert_eq!(sent, [UiCommand::SetWait(ParticipantId(4), true)]);
        }

        #[test]
        fn the_download_bar_tells_how_much_is_there() {
            let mut snap = waiting("ann");
            let entry = ProgressEntry {
                participant_id: ParticipantId(4),
                item_id: ItemId(1),
                delivery: Delivery::Download { bytes: 45, total: 100 },
                drift_ms: None,
            };
            snap.progress.insert(ParticipantId(4), entry);
            let mut app = shown(snap);
            // The bar itself has the text as its name.
            let tip = |app: &TestApp| {
                app.harness.query_by_role_and_label(Role::Label, "Downloading: 45%").is_some()
            };
            assert!(!tip(&app), "only on hover");
            app.harness.get_by_role(Role::ProgressIndicator).hover();
            app.harness.run();
            assert!(tip(&app));
        }

        #[test]
        fn a_guest_without_control_sees_none_of_it() {
            let mut snap = waiting("ann");
            snap.room.as_mut().unwrap().control_mode = ControlMode::HostOnly;
            let app = shown(snap);
            for label in ["Don't wait", "Start without", "⋯"] {
                assert_eq!(app.harness.query_all_by_label_contains(label).count(), 0, "{label}");
            }
        }

        /// The smallest window, the longest names.
        #[test]
        fn nothing_sticks_out_of_the_smallest_window() {
            let hint = DelayHint { participant_id: ParticipantId(4), nickname: LONG.into() };
            let mut snap = waiting(LONG);
            snap.room.as_mut().unwrap().participants[2].status = PlayerReport::Loading;
            snap.room.as_mut().unwrap().participants[2].nickname = LONG.to_uppercase();
            snap.delay_hint = Some(hint);
            let mut app = crate::testing::app(crate::testing::config());
            app.harness.set_size(egui::vec2(640.0, 420.0));
            app.ends.state.send(snap).unwrap();
            app.harness.run();
            let buttons: Vec<_> = app
                .harness
                .query_all_by_label_contains("wait")
                .map(|n| (format!("{n:?}"), n.rect()))
                .collect();
            assert!(buttons.len() >= 5, "{buttons:?}");
            let name = app.harness.get_by_label(LONG).rect();
            let menu = app.harness.get_all_by_label("⋯").last().expect("ann's").rect();
            assert!(name.right() <= menu.left(), "{name:?} runs under {menu:?}");
            for (label, rect) in buttons {
                assert!(rect.right() <= 640.0 && rect.left() >= 0.0, "{label:?} at {rect:?}");
            }
        }

        /// Someone loads the item between the press and the release: the next one's button
        /// takes the place of theirs, and must not take the click.
        #[test]
        fn a_click_is_for_whom_it_was_pressed_on() {
            let both = || {
                let mut s = waiting("ann");
                s.room.as_mut().unwrap().participants[2].status = PlayerReport::Loading;
                s
            };
            let mut app = shown(both());
            let button = app.harness.get_by_role_and_label(Role::Button, "Don't wait for bob");
            let pos = button.rect().center();
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            app.harness.event(egui::Event::PointerMoved(pos));
            app.harness.event(button(true));
            app.harness.step();
            app.ends.state.send(waiting("ann")).unwrap();
            app.harness.step();
            app.harness.step();
            app.harness.event(button(false));
            app.harness.run();
            let sent = app.sent();
            assert!(!sent.contains(&UiCommand::SetWait(ParticipantId(4), false)), "{sent:?}");
        }

        #[test]
        fn a_long_name_leaves_room_for_the_control_pill() {
            for size in [egui::vec2(640.0, 420.0), egui::vec2(1100.0, 700.0)] {
                let mut snap = waiting(LONG);
                snap.is_host = true;
                let room = snap.room.as_mut().unwrap();
                room.control_mode = ControlMode::Selected;
                room.participants[1].is_host = true;
                room.participants[3].can_control = true;
                let mut app = crate::testing::app(crate::testing::config());
                app.harness.set_size(size);
                app.ends.state.send(snap).unwrap();
                app.harness.run();
                let pill = app.harness.get_by_label("control").rect();
                let menus: Vec<_> = app.harness.get_all_by_label("⋯").map(|n| n.rect()).collect();
                let menu = menus[menus.len() - 1];
                assert!((menu.right() - menus[0].right()).abs() < 1.0, "the menu is pushed aside");
                assert!(pill.right() <= menu.left(), "{size:?}: {pill:?} under {menu:?}");
            }
        }
    }
}

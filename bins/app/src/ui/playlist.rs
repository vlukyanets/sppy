//! What is playing (title and transport) and the playlist.

use sppy_client_core::api::{Snapshot, UiCommand};
use sppy_client_core::notice::fmt_time;
use sppy_proto::{ItemId, Repeat, RoomState, Source};

use super::theme;
use crate::app::SppyApp;

/// The current item's title and the transport: previous, play/pause, next, the position.
pub fn now_playing(app: &mut SppyApp, ui: &mut egui::Ui, snap: &Snapshot) {
    let (Some(_), Some(pb)) = (&snap.room, &snap.playback) else { return };
    let can = snap.can_control() && snap.connected();
    let ids: Vec<ItemId> = snap.playlist.iter().map(|i| i.item_id).collect();
    let pos_in_list = pb.item_id.and_then(|id| ids.iter().position(|i| *i == id));
    let current = pos_in_list.map(|i| &snap.playlist[i]);

    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            match current {
                Some(item) => {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("NOW PLAYING").small().strong().color(theme::MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if let Some(speed) = speed_choice(ui, pb.speed, can)
                                && can
                            {
                                app.send(UiCommand::SetSpeed(speed));
                            }
                        });
                    });
                    ui.add(
                        egui::Label::new(egui::RichText::new(&item.title).heading().strong())
                            .truncate(),
                    );
                }
                None => {
                    ui.label(
                        egui::RichText::new("Nothing is playing").heading().color(theme::MUTED),
                    );
                }
            }
            ui.add_space(6.0);
            let duration = current.and_then(|i| i.duration_ms);
            let beside = ui.horizontal(|ui| {
                ui.add_enabled_ui(can, |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let prev = pos_in_list.and_then(|i| i.checked_sub(1)).map(|i| ids[i]);
                    let next = pos_in_list.and_then(|i| ids.get(i + 1)).copied();
                    let has = current.is_some();
                    let button = |ui: &mut egui::Ui, on: bool, icon, main: bool, hint: &str| {
                        let size = if main { 38.0 } else { 32.0 };
                        ui.add_enabled_ui(on, |ui| theme::transport(ui, icon, size, main))
                            .inner
                            .on_hover_text(hint)
                            .clicked()
                    };
                    if button(ui, prev.is_some(), theme::Transport::Previous, false, "Previous")
                        && let Some(id) = prev
                    {
                        app.send(UiCommand::PlaylistSelect(id));
                    }
                    let plays = pb.wants_to_play();
                    let (icon, hint) = if plays {
                        (theme::Transport::Pause, "Pause")
                    } else {
                        (theme::Transport::Play, "Play")
                    };
                    if button(ui, has, icon, true, hint) {
                        app.send(if plays { UiCommand::Pause } else { UiCommand::Play });
                    }
                    if button(ui, next.is_some(), theme::Transport::Next, false, "Next")
                        && let Some(id) = next
                    {
                        app.send(UiCommand::PlaylistSelect(id));
                    }
                    if button(ui, has, theme::Transport::Restart, false, "From the start") {
                        app.send(UiCommand::Seek(0));
                    }
                });
                // In a small window the slider would lie over the buttons.
                let beside = duration.is_none() || ui.available_width() >= POSITION_WIDTH;
                if beside {
                    position(app, ui, pb.position_ms, duration, can);
                }
                beside
            });
            if !beside.inner {
                ui.horizontal(|ui| position(app, ui, pb.position_ms, duration, can));
            }
            if ui.add_enabled_ui(can, |ui| undo_jump(ui, snap)).inner {
                app.send(UiCommand::UndoSeek);
            }
        });
}

/// What the slider and the longest times ("10:00:00 / 10:00:00") take beside the buttons.
const POSITION_WIDTH: f32 = 250.0;

/// Where the room is, and a slider to jump with if the length is known.
fn position(app: &mut SppyApp, ui: &mut egui::Ui, told_ms: u64, duration: Option<u64>, can: bool) {
    let pos = app.handle.expected_position_ms().unwrap_or(told_ms);
    let times = match duration {
        Some(d) => format!("{} / {}", fmt_time(pos.min(d)), fmt_time(d)),
        None => fmt_time(pos),
    };
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.label(egui::RichText::new(times).monospace().color(theme::MUTED));
        if let Some(d) = duration {
            ui.spacing_mut().slider_width = ui.available_width().max(60.0);
            let mut v = pos.min(d) as f64;
            let slider = egui::Slider::new(&mut v, 0.0..=d as f64).show_value(false);
            let r = ui.add_enabled(can, slider);
            ui.ctx().accesskit_node_builder(r.id, |node| node.set_label("Position"));
            if r.drag_stopped() || (r.changed() && !r.dragged()) {
                app.send(UiCommand::Seek(v as u64));
            }
        }
    });
}

/// What the server takes.
const SPEEDS: std::ops::RangeInclusive<f64> = 0.25..=4.0;
const SPEED_STEP: f64 = 0.05;

/// The speed the room plays at, and the one set instead: a slider with the normal speed in
/// the middle, and beside it the number, which brings the normal one back. For a layout from
/// right to left.
fn speed_choice(ui: &mut egui::Ui, speed: f64, can: bool) -> Option<f64> {
    let mut v = speed;
    ui.spacing_mut().slider_width = 120.0;
    let mut slider = egui::Slider::new(&mut v, SPEEDS).logarithmic(true).show_value(false);
    // With steps it would move a speed between two of them by itself, for the whole room.
    if ((speed / SPEED_STEP).round() * SPEED_STEP - speed).abs() < 1e-6 {
        slider = slider.step_by(SPEED_STEP);
    }
    let r = ui.add_enabled(can, slider).on_hover_text("Speed, for everyone in the room");
    ui.ctx().accesskit_node_builder(r.id, |node| node.set_label("Speed"));
    // The steps are added up from the lowest one, which leaves 1.2000000000000002.
    let v = (v * 100.0).round() / 100.0;
    let normal = ui
        .add_enabled(can && v != 1.0, egui::Button::new(format!("{v}×")))
        .on_hover_text("Back to normal speed");
    if normal.clicked() {
        return Some(1.0);
    }
    let set = r.drag_stopped() || (r.changed() && !r.dragged());
    (set && v != speed).then_some(v)
}

/// After a jump in the room, for a while: who jumped where, and a button back to where the
/// room was (for those who may control playback). Whether it was clicked.
fn undo_jump(ui: &mut egui::Ui, snap: &Snapshot) -> bool {
    let current = snap.playback.as_ref().and_then(|p| p.item_id);
    let Some(undo) = snap.undo_seek.as_ref().filter(|u| Some(u.item_id) == current) else {
        return false;
    };
    if !snap.can_control() {
        return false;
    }
    let mut clicked = false;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        clicked = ui
            .button(format!("Back to {}", fmt_time(undo.back_to_ms)))
            .on_hover_text("Take the room back to where it was before this jump")
            .clicked();
        theme::muted(ui, &format!("{} jumped to {}", undo.by, fmt_time(undo.to_ms)));
    });
    clicked
}

/// Something typed into the link field that will not be taken (empty is not refused).
fn link_refused(typed: &str) -> bool {
    let typed = typed.trim();
    !typed.is_empty()
        && sppy_common::weblink::web_link(&sppy_client_core::media::normalize_url(typed)).is_none()
}

fn repeat_text(r: Repeat) -> &'static str {
    match r {
        Repeat::Off => "No repeat",
        Repeat::All => "Repeat all",
        Repeat::One => "Repeat one",
    }
}

/// Repeat and Shuffle above the list (for those who may edit the playlist); what to send.
fn playlist_controls(ui: &mut egui::Ui, room: &RoomState, items: usize) -> Option<UiCommand> {
    let mut out = None;
    ui.horizontal(|ui| {
        let mut repeat = room.repeat;
        egui::ComboBox::from_id_salt("repeat")
            .selected_text(repeat_text(repeat))
            .show_ui(ui, |ui| {
                for r in [Repeat::Off, Repeat::All, Repeat::One] {
                    ui.selectable_value(&mut repeat, r, repeat_text(r));
                }
            })
            .response
            .on_hover_text("What comes after an item played to its end");
        if repeat != room.repeat {
            out = Some(UiCommand::SetRepeat(repeat));
        }
        if ui
            .add_enabled(items > 1, egui::Button::new("Shuffle"))
            .on_hover_text("Put the items after the current one in a random order")
            .clicked()
        {
            out = Some(UiCommand::PlaylistShuffle);
        }
    });
    out
}

pub fn show(app: &mut SppyApp, ui: &mut egui::Ui, snap: &Snapshot) {
    let (Some(room), Some(pb)) = (&snap.room, &snap.playback) else { return };
    let can = snap.can_control();
    let can_now = can && snap.connected();
    let ids: Vec<ItemId> = snap.playlist.iter().map(|i| i.item_id).collect();

    if can
        && !snap.playlist.is_empty()
        && let Some(cmd) =
            ui.add_enabled_ui(can_now, |ui| playlist_controls(ui, room, snap.playlist.len())).inner
        && can_now
    {
        app.send(cmd);
    }
    for (idx, item) in snap.playlist.iter().enumerate() {
        let is_current = Some(item.item_id) == pb.item_id;
        let id = ui.scope_id().with(("playlist-row", item.item_id));
        theme::row(ui, id, is_current, |ui, hovered| {
            ui.label(
                egui::RichText::new(format!("{:>2}", idx + 1)).monospace().color(theme::MUTED),
            );
            let mut text = egui::RichText::new(&item.title);
            if is_current {
                text = text.strong().color(ui.visuals().strong_text_color());
            } else if item.watched {
                text = text.color(theme::MUTED);
            }
            if item.watched {
                ui.label(egui::RichText::new("✓").color(theme::MUTED)).on_hover_text("Watched");
            }
            let r = ui.add(egui::Label::new(text).truncate().sense(egui::Sense::click()));
            // Double-click plays another item; on the current one it would restart it for everyone.
            if can_now && !is_current && r.on_hover_text("Double-click to play").double_clicked() {
                app.send(UiCommand::PlaylistSelect(item.item_id));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if hovered {
                    if can_now {
                        if theme::icon(ui, "✕", "Remove") {
                            app.send(UiCommand::PlaylistRemove(item.item_id));
                        }
                        if idx + 1 < ids.len() && theme::icon(ui, "▼", "Move down") {
                            app.send(UiCommand::PlaylistMove {
                                item_id: item.item_id,
                                after: Some(ids[idx + 1]),
                            });
                        }
                        if idx > 0 && theme::icon(ui, "▲", "Move up") {
                            let after = if idx >= 2 { Some(ids[idx - 2]) } else { None };
                            app.send(UiCommand::PlaylistMove { item_id: item.item_id, after });
                        }
                        let hint =
                            if item.watched { "Mark as not watched" } else { "Mark as watched" };
                        if theme::icon(ui, if item.watched { "○" } else { "✓" }, hint) {
                            app.send(UiCommand::SetWatched(item.item_id, !item.watched));
                        }
                    }
                    if matches!(item.source, Source::File { .. })
                        && theme::icon(ui, "My file…", "Play my own copy of this file")
                        && let Some(path) = rfd::FileDialog::new().pick_file()
                    {
                        app.send(UiCommand::ChooseLocalFile { item_id: item.item_id, path });
                    }
                } else if let Some(d) = item.duration_ms {
                    ui.label(egui::RichText::new(fmt_time(d)).monospace().color(theme::MUTED));
                } else if matches!(item.source, Source::Url { .. }) {
                    theme::pill(ui, "link", theme::MUTED);
                }
            });
        });
    }
    if snap.playlist.is_empty() {
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(
                "The playlist is empty. Add files in the Library tab or a link below.",
            )
            .color(theme::MUTED),
        );
    }

    if can {
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut app.ui.url)
                    .hint_text("Paste a link (YouTube, …)")
                    .desired_width((ui.available_width() - 110.0).max(160.0)),
            );
            let typed = app.ui.url.trim().to_owned();
            let link =
                sppy_common::weblink::web_link(&sppy_client_core::media::normalize_url(&typed));
            if ui.add_enabled(can_now && link.is_some(), egui::Button::new("Add link")).clicked()
                && let Some(url) = link.clone()
            {
                app.send(UiCommand::PlaylistAdd(vec![Source::Url { url }]));
                app.ui.url.clear();
            }
        });
        if link_refused(&app.ui.url) {
            ui.colored_label(
                super::RED,
                "Not a link players can open: only plain http(s) links, without spaces, \
                 backslashes or a user name",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};
    use sppy_proto::*;

    use super::*;

    /// A room with `items` links in its playlist.
    fn room(items: u64, repeat: Repeat) -> (RoomState, usize) {
        let room = RoomState {
            room_id: RoomId::main(),
            participants: vec![],
            control_mode: ControlMode::Everyone,
            lag_policy: LagPolicy::default(),
            ready_check: false,
            repeat,
            settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
        };
        (room, items as usize)
    }

    fn controls((room, items): (RoomState, usize)) -> Harness<'static, Vec<UiCommand>> {
        let mut h = Harness::builder().with_size([360.0, 160.0]).build_ui_state(
            move |ui, sent: &mut Vec<UiCommand>| {
                theme::apply(ui.ctx());
                sent.extend(playlist_controls(ui, &room, items));
            },
            Vec::new(),
        );
        h.run();
        h
    }

    #[test]
    fn shuffle_is_sent_and_needs_two_items() {
        let mut h = controls(room(3, Repeat::Off));
        h.get_by_role_and_label(Role::Button, "Shuffle").click();
        h.run();
        assert!(matches!(h.state()[..], [UiCommand::PlaylistShuffle]));
        let mut h = controls(room(1, Repeat::Off));
        h.get_by_role_and_label(Role::Button, "Shuffle").click();
        h.run();
        assert!(h.state().is_empty(), "nothing to shuffle with one item");
    }

    fn jumped(control: ControlMode) -> Snapshot {
        use sppy_client_core::api::UndoSeek;
        let me = Participant {
            id: ParticipantId(2),
            nickname: "me".into(),
            is_host: false,
            can_control: false,
            waited_for: true,
            connected: true,
            status: PlayerReport::Loading,
            ready: false,
        };
        let room =
            RoomState { participants: vec![me], control_mode: control, ..room(1, Repeat::Off).0 };
        let playback = PlaybackState {
            run: RunId(1),
            item_id: Some(ItemId(1)),
            stage: Stage::Playing,
            position_ms: 2_700_000,
            at_server_ms: 0,
            speed: 1.0,
            cause: None,
        };
        Snapshot {
            me: Some(ParticipantId(2)),
            room: Some(room),
            playback: Some(playback),
            undo_seek: Some(UndoSeek {
                item_id: ItemId(1),
                back_to_ms: 754_000,
                to_ms: 2_700_000,
                by: "bob".into(),
            }),
            ..Snapshot::default()
        }
    }

    fn undo(snap: Snapshot) -> Harness<'static, u32> {
        let mut h = Harness::builder().with_size([480.0, 80.0]).build_ui_state(
            move |ui, clicks: &mut u32| {
                theme::apply(ui.ctx());
                *clicks += u32::from(undo_jump(ui, &snap));
            },
            0,
        );
        h.run();
        h
    }

    /// After a jump, a button takes the room back to where it was.
    #[test]
    fn a_jump_can_be_taken_back() {
        let mut h = undo(jumped(ControlMode::Everyone));
        h.get_by_label("bob jumped to 45:00");
        h.get_by_role_and_label(Role::Button, "Back to 12:34").click();
        h.run();
        assert_eq!(*h.state(), 1);

        let h = undo(jumped(ControlMode::HostOnly));
        assert!(h.query_by_role_and_label(Role::Button, "Back to 12:34").is_none(), "not mine");
        let h = undo(Snapshot { undo_seek: None, ..jumped(ControlMode::Everyone) });
        assert!(h.query_by_role(Role::Button).is_none());
    }

    #[test]
    fn a_link_that_would_be_refused_is_named_before_adding() {
        assert!(!link_refused(""));
        assert!(!link_refused("youtube.com/watch?v=x"), "https:// is added");
        assert!(!link_refused(" https://example.org/v "));
        assert!(link_refused("https://youtube.com\\@evil.example/v"));
        assert!(link_refused("file:///etc/passwd"));
        assert!(link_refused("two words"));
    }

    #[test]
    fn repeat_is_picked_from_the_list() {
        let mut h = controls(room(3, Repeat::Off));
        let combo = h.get_by_role(Role::ComboBox);
        assert_eq!(combo.value().as_deref(), Some("No repeat"));
        combo.click();
        h.run();
        h.get_by_label("Repeat one").click();
        h.run();
        assert!(matches!(h.state()[..], [UiCommand::SetRepeat(Repeat::One)]), "{:?}", h.state());
    }

    /// At `speed`, in a window as small as it gets.
    fn at_speed(speed: f64, control: ControlMode) -> crate::testing::TestApp {
        let mut app = crate::testing::app(crate::testing::config());
        app.harness.set_size(egui::vec2(640.0, 420.0));
        let mut snap = jumped(control);
        snap.undo_seek = None;
        snap.connection = sppy_client_core::api::ConnState::Connected;
        snap.playback.as_mut().unwrap().speed = speed;
        let film = |id| Item {
            item_id: ItemId(id),
            source: Source::Url { url: "https://example.org/v".into() },
            title: format!("Film {id}"),
            duration_ms: Some(36_000_000),
            added_by: ParticipantId(2),
            subtitles: vec![],
            fingerprint: None,
            watched: false,
        };
        snap.playlist = vec![film(1), film(2)];
        app.show(snap);
        app
    }

    /// Nothing lies over the buttons: a click on one is not a jump for the whole room.
    #[test]
    fn the_buttons_can_be_clicked_in_a_small_window() {
        let mut app = at_speed(1.0, ControlMode::Everyone);
        app.sent();
        app.harness.get_by_label("Next").click();
        app.harness.run();
        assert_eq!(app.sent(), [UiCommand::PlaylistSelect(ItemId(2))]);
        app.harness.get_by_label("From the start").click();
        app.harness.run();
        assert_eq!(app.sent(), [UiCommand::Seek(0)]);
        // And there is a slider to drag.
        let slider = app.harness.get_by_role_and_label(Role::Slider, "Position").rect();
        assert!(slider.width() >= 60.0 && slider.right() <= 640.0, "{slider}");
    }

    #[test]
    fn the_speed_of_the_room_is_set_with_a_slider() {
        let mut app = at_speed(1.0, ControlMode::Everyone);
        app.sent();
        let slider = app.harness.get_by_role_and_label(Role::Slider, "Speed").rect();
        assert!(slider.right() <= 640.0, "{slider}");
        // Normal speed is in the middle, half and double as far from it.
        let at = |part: f32| slider.lerp_inside(egui::vec2(part, 0.5));
        app.harness.drag_at(at(0.5));
        app.harness.run();
        for (part, shown) in [(0.0, "0.25×"), (1.0, "4×")] {
            app.harness.hover_at(at(part));
            app.harness.run();
            app.harness.get_by_label(shown);
        }
        assert_eq!(app.sent(), [], "nothing is sent while it is dragged");
        app.harness.drop_at(at(1.0));
        app.harness.run();
        assert_eq!(app.sent(), [UiCommand::SetSpeed(4.0)]);
    }

    /// Exactly: hitting it with the slider would take a steady hand.
    #[test]
    fn a_click_on_the_speed_brings_the_normal_one_back() {
        let mut app = at_speed(1.35, ControlMode::Everyone);
        app.sent();
        app.harness.get_by_role_and_label(Role::Button, "1.35×").click();
        app.harness.run();
        assert_eq!(app.sent(), [UiCommand::SetSpeed(1.0)]);
    }

    /// Whatever only asks the server for something is off while there is no connection: it
    /// would be dropped. What is typed stays, to be used once the room is back.
    #[test]
    fn without_a_connection_nothing_is_asked_of_the_server() {
        use sppy_client_core::api::{ConnState, DelayHint};
        let mut app = at_speed(1.0, ControlMode::Everyone);
        app.harness.set_size(egui::vec2(980.0, 1000.0));
        app.harness.state_mut().ui.url = "https://example.org/new".into();
        let mut online = Snapshot {
            is_host: true,
            library: Some(vec![]),
            delay_hint: Some(DelayHint {
                participant_id: ParticipantId(2),
                nickname: "bob".into(),
            }),
            undo_seek: jumped(ControlMode::Everyone).undo_seek,
            playback: app.harness.state().snapshot().playback,
            playlist: app.harness.state().snapshot().playlist,
            ..crate::testing::in_room(1, "bob")
        };
        // It waits for everyone to say that they are ready.
        online.room.as_mut().unwrap().ready_check = true;
        online.playback.as_mut().unwrap().stage = Stage::Waiting(Wait {
            reason: WaitReason::ItemStart,
            waiting_for: vec![ParticipantId(1), ParticipantId(2)],
            then_play: true,
        });
        let connection = ConnState::Reconnecting { attempt: 1, refused: None };
        let offline = Snapshot { connection, ..online.clone() };
        for (snap, off) in [(online, false), (offline, true)] {
            app.show(snap);
            let node = |role, label: &str| {
                let node = app.harness.get_by_role_and_label(role, label);
                assert_eq!(node.accesskit_node().is_disabled(), off, "{label}, offline: {off}");
            };
            for label in ["Pause", "Next", "From the start"] {
                let node = app.harness.get_by_label(label);
                assert_eq!(node.accesskit_node().is_disabled(), off, "{label}, offline: {off}");
            }
            for button in [
                "Back to 12:34",
                "Shuffle",
                "Add link",
                "⋯",
                "Rotate invite",
                "Don't wait",
                "Start without them",
                "Don't wait for bob",
            ] {
                node(Role::Button, button);
            }
            node(Role::Slider, "Position");
            node(Role::Slider, "Speed");
            node(Role::CheckBox, "on Ready");
            node(Role::CheckBox, "I'm ready");
            let lists = app.harness.get_all_by_role(Role::ComboBox);
            assert!(lists.into_iter().all(|n| n.accesskit_node().is_disabled() == off));
            app.harness.state_mut().ui.tab = crate::app::Tab::Library;
            app.harness.run();
            let rescan = app.harness.get_by_role_and_label(Role::Button, "Rescan");
            assert_eq!(rescan.accesskit_node().is_disabled(), off, "Rescan");
            app.harness.state_mut().ui.tab = crate::app::Tab::Playlist;
        }
        assert_eq!(app.harness.state().ui.url, "https://example.org/new");
    }

    /// Also one between the steps of the slider; those who may not change it see it all the same.
    #[test]
    fn the_speed_of_the_room_is_shown_to_everyone() {
        for (control, may) in [(ControlMode::Everyone, true), (ControlMode::HostOnly, false)] {
            let mut app = at_speed(1.13, control);
            let speed = app.harness.get_by_role_and_label(Role::Slider, "Speed");
            assert_eq!(speed.accesskit_node().numeric_value(), Some(1.13));
            app.harness.get_by_label("1.13×");
            assert_eq!(speed.accesskit_node().is_disabled(), !may);
            let sent = app.sent();
            let set = sent.iter().any(|c| matches!(c, UiCommand::SetSpeed(_)));
            assert!(!set, "shown, not changed: {sent:?}");
        }
    }
}

//! What is playing (title and transport) and the playlist.

use sppy_client_core::api::{Snapshot, UiCommand};
use sppy_client_core::media::normalize_url;
use sppy_client_core::notice::fmt_time;
use sppy_common::weblink::WebLink;
use sppy_proto::{ItemId, Repeat, RoomState, Source};

use super::theme;
use crate::app::SppyApp;
use crate::picker::Pick;

/// What [`now_playing`] takes at most: in a small window, where the position has a row of
/// its own.
pub const NOW_PLAYING_HEIGHT: f32 = 185.0;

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
            if r.dragged() {
                let time = egui::Tooltip::always_open(
                    ui.ctx().clone(),
                    ui.layer_id(),
                    r.id.with("time"),
                    egui::PopupAnchor::Pointer,
                );
                let text = egui::RichText::new(fmt_time(v as u64)).monospace();
                time.show(|ui| ui.add(egui::Label::new(text).extend()));
            }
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
    !typed.is_empty() && WebLink::parse(&normalize_url(typed)).is_none()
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
        let list = egui::ComboBox::from_id_salt("repeat");
        let options = [Repeat::Off, Repeat::All, Repeat::One];
        theme::choice(ui, list, &mut repeat, &options, repeat_text)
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

/// A row of the playlist on its way to another place.
struct DraggedItem(ItemId);

/// The item being dragged. Without the right to move it any longer, or without a
/// connection, it is let go.
fn dragged_item(ui: &egui::Ui, can: bool) -> Option<ItemId> {
    let item = egui::DragAndDrop::payload::<DraggedItem>(ui.ctx())?;
    if !can {
        egui::DragAndDrop::clear_payload(ui.ctx());
        return None;
    }
    Some(item.0)
}

/// Shows where the dragged item would go. Once it is dropped: the item it is to come after
/// (`None`: it becomes the first), if that is another place than the one it has.
fn drop_place(
    ui: &egui::Ui,
    ids: &[ItemId],
    rows: &[egui::Rect],
    dragged: ItemId,
) -> Option<Option<ItemId>> {
    // Someone else may have removed it meanwhile.
    let from = ids.iter().position(|i| *i == dragged)?;
    let pointer = ui.input(|i| i.pointer.interact_pos())?;
    // Beside the list it is given up.
    if !ui.clip_rect().x_range().contains(pointer.x) {
        return None;
    }
    let gap = rows.iter().filter(|r| r.center().y < pointer.y).count();
    let released = ui.input(|i| i.pointer.primary_released());
    if !released {
        scroll_at_the_edge(ui, pointer.y);
    }
    if gap == from || gap == from + 1 {
        return None;
    }
    let y = match gap {
        0 => rows[0].top() - 0.5 * ui.spacing().item_spacing.y,
        _ => rows[gap - 1].bottom() + 0.5 * ui.spacing().item_spacing.y,
    };
    ui.painter().hline(rows[from].x_range(), y, egui::Stroke::new(2.0, theme::ACCENT));
    released.then(|| gap.checked_sub(1).map(|before| ids[before]))
}

/// Scroll a list longer than the window while an item is held near its edge, the faster
/// the nearer.
fn scroll_at_the_edge(ui: &egui::Ui, y: f32) {
    const EDGE: f32 = 40.0;
    const FASTEST: f32 = 700.0; // points a second
    let view = ui.clip_rect().y_range();
    let up = (view.min + EDGE - y).clamp(0.0, EDGE);
    let down = (y - (view.max - EDGE)).clamp(0.0, EDGE);
    if up == down {
        return;
    }
    let dt = ui.input(|i| i.stable_dt).min(0.1);
    let by = (up - down) / EDGE * FASTEST * dt;
    ui.scroll_with_delta_animation(egui::vec2(0.0, by), egui::style::ScrollAnimation::none());
    ui.ctx().request_repaint();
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
    let dragged = dragged_item(ui, can_now);
    let list = ui.scope_id();
    let height = theme::row_height(ui);
    // Also when it has been scrolled out of view: a drag ends with what is dragged.
    let held = dragged.and_then(|d| ids.iter().position(|id| *id == d));
    let rows = theme::rows(
        ui,
        ids.len(),
        |_| height,
        held,
        |ui, idx| {
            let item = &snap.playlist[idx];
            let is_current = Some(item.item_id) == pb.item_id;
            let id = list.with(("playlist-row", item.item_id));
            let add = |ui: &mut egui::Ui, hovered: bool| {
                // The rows the item is dragged over offer nothing meanwhile.
                let hovered = hovered && dragged.is_none();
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
                if can_now
                    && !is_current
                    && r.on_hover_text("Double-click to play").double_clicked()
                {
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
                            let hint = if item.watched {
                                "Mark as not watched"
                            } else {
                                "Mark as watched"
                            };
                            if theme::icon(ui, if item.watched { "○" } else { "✓" }, hint) {
                                app.send(UiCommand::SetWatched(item.item_id, !item.watched));
                            }
                        }
                        if item.source.file_id().is_some()
                            && theme::icon(ui, "My file…", "Play my own copy of this file")
                        {
                            app.pick(ui.ctx(), Pick::Copy(item.item_id));
                        }
                    } else if let Some(d) = item.duration_ms {
                        ui.label(egui::RichText::new(fmt_time(d)).monospace().color(theme::MUTED));
                    } else if matches!(item.source, Source::Url { .. }) {
                        theme::pill(ui, "link", theme::MUTED);
                    }
                });
            };
            // Under what is in the row, so that its buttons and the double click still work.
            let sense = if can_now { egui::Sense::click_and_drag() } else { egui::Sense::hover() };
            let row = egui::UiBuilder::new().id_salt(("drag", item.item_id)).sense(sense);
            let row = ui.scope_builder(row, |ui| {
                // Dragging over a title would select its text.
                ui.style_mut().interaction.selectable_labels &= !can_now;
                if dragged == Some(item.item_id) {
                    ui.multiply_opacity(0.5);
                }
                theme::row(ui, id, is_current, add);
            });
            if can_now && row.response.drag_started_by(egui::PointerButton::Primary) {
                egui::DragAndDrop::set_payload(ui.ctx(), DraggedItem(item.item_id));
            }
        },
    );
    if let Some(item_id) = dragged
        && let Some(after) = drop_place(ui, &ids, &rows, item_id)
    {
        app.send(UiCommand::PlaylistMove { item_id, after });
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
            let edit = ui.add(
                egui::TextEdit::singleline(&mut app.ui.room.url)
                    .hint_text("Paste a link (YouTube, …)")
                    .desired_width((ui.available_width() - 110.0).max(160.0)),
            );
            ui.ctx().accesskit_node_builder(edit.id, |node| node.set_label("Link to add"));
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if enter {
                edit.request_focus();
            }
            let typed = app.ui.room.url.trim().to_owned();
            let link = WebLink::parse(&normalize_url(&typed));
            let ok = can_now && link.is_some();
            let clicked = ui.add_enabled(ok, egui::Button::new("Add link")).clicked();
            if (clicked || (enter && ok))
                && let Some(link) = link
            {
                app.send(UiCommand::PlaylistAdd(vec![Source::Url { url: link.into() }]));
                app.ui.room.url.clear();
            }
        });
        if link_refused(&app.ui.room.url) {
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
    use std::sync::Arc;

    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};
    use sppy_proto::*;

    use super::*;

    /// A room with `items` links in its playlist.
    fn room(items: u64, repeat: Repeat) -> (RoomState, usize) {
        (RoomState { repeat, ..samples::room(vec![]) }, items as usize)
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
        let me = samples::participant(2, "me");
        let room = RoomState { control_mode: control, ..samples::room(vec![me]) };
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
        snap.playlist = vec![film(1), film(2)].into();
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

    /// Where the room would go is told before the slider is let go.
    #[test]
    fn the_time_is_shown_while_the_position_is_dragged() {
        let mut app = at_speed(1.0, ControlMode::Everyone);
        app.sent();
        let duration = app.harness.state().snapshot().playlist[0].duration_ms.unwrap();
        let slider = app.harness.get_by_role_and_label(Role::Slider, "Position").rect();
        let (start, half) = (slider.left_center(), slider.center());
        let time = fmt_time(duration / 2);
        app.harness.drag_at(start);
        app.harness.run();
        assert!(app.harness.query_by_label(&time).is_none());
        app.harness.hover_at(half);
        app.harness.run();
        let shown = app.harness.get_by_label(&time).rect();
        assert!(shown.height() < 20.0, "on one line: {shown:?}");
        assert_eq!(app.sent(), [], "nothing is sent while it is dragged");
        app.harness.drop_at(half);
        app.harness.run();
        assert_eq!(app.sent(), [UiCommand::Seek(duration / 2)]);
        assert!(app.harness.query_by_label(&time).is_none());
    }

    /// The window goes on while the system's one to pick a file is open.
    #[test]
    fn my_own_file_is_picked_while_the_room_goes_on() {
        let (mut app, mut snap) = films(2, ControlMode::Everyone);
        Arc::make_mut(&mut snap.playlist)[1].source = Source::File { file_id: FileId("f".into()) };
        let ask = |app: &mut crate::testing::TestApp, snap: &Snapshot| {
            app.show(snap.clone());
            let at = row(app, 2).center();
            app.harness.hover_at(at);
            app.harness.run();
            app.harness.get_by_label("My file…").click();
            app.harness.run();
        };
        let mut answers = app.answer_picks();
        ask(&mut app, &snap);
        let (pick, answer) = answers.try_recv().expect("asked for a file");
        assert_eq!(pick, Pick::Copy(ItemId(2)));
        app.harness.get_by_label("Next").click();
        app.harness.run();
        assert_eq!(app.sent(), [UiCommand::PlaylistSelect(ItemId(2))]);
        ask(&mut app, &snap);
        assert!(answers.try_recv().is_err(), "one at a time");
        answer.send(Some("/films/mine.mkv".into())).unwrap();
        let chosen = app.wait_for("the file", |c| match c {
            UiCommand::ChooseLocalFile { item_id, path } => Some((*item_id, path.clone())),
            _ => None,
        });
        assert_eq!(chosen, (ItemId(2), "/films/mine.mkv".into()));

        // In the next room the same number is another item.
        ask(&mut app, &snap);
        let _late = answers.try_recv().expect("asked again");
        assert!(!app.harness.state().picker.is_free());
        app.show(Snapshot::default());
        assert!(app.harness.state().picker.is_free(), "the answer is of no interest");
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
        app.harness.state_mut().ui.room.url = "https://example.org/new".into();
        let mut online = Snapshot {
            is_host: true,
            library: Some(Arc::default()),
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
        assert_eq!(app.harness.state().ui.room.url, "https://example.org/new");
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

    /// `n` films ("Film 1" is playing) in a room where I am not the host.
    fn films(n: u64, control: ControlMode) -> (crate::testing::TestApp, Snapshot) {
        let mut app = at_speed(1.0, control);
        app.harness.set_size(egui::vec2(980.0, 640.0));
        let mut snap = app.harness.state().snapshot();
        let first = snap.playlist[0].clone();
        snap.playlist = (1..=n)
            .map(|id| Item { item_id: ItemId(id), title: format!("Film {id}"), ..first.clone() })
            .collect::<Vec<_>>()
            .into();
        app.show(snap.clone());
        app.sent();
        (app, snap)
    }

    /// Where the title of the film stands in the list ("Film 1" is also in *Now playing*).
    fn row(app: &crate::testing::TestApp, id: u64) -> egui::Rect {
        let title = format!("Film {id}");
        let rows = app.harness.get_all_by_label(&title).map(|n| n.rect());
        rows.max_by(|a, b| a.top().total_cmp(&b.top())).expect("in the list")
    }

    /// Press on the film, move the pointer to `to` and stay there.
    fn drag(app: &mut crate::testing::TestApp, id: u64, to: egui::Pos2) {
        let from = row(app, id).center();
        app.harness.drag_at(from);
        app.harness.run();
        app.harness.hover_at(from.lerp(to, 0.5));
        app.harness.run();
        app.harness.hover_at(to);
        app.harness.run();
    }

    fn moved(item: u64, after: Option<u64>) -> UiCommand {
        UiCommand::PlaylistMove { item_id: ItemId(item), after: after.map(ItemId) }
    }

    #[test]
    fn an_item_is_dragged_to_another_place() {
        let (mut app, _) = films(4, ControlMode::Everyone);
        // (what, onto which row, its lower half, what is asked for)
        for (id, onto, lower, asked) in [
            (1, 3, true, Some(moved(1, Some(3)))),
            (1, 3, false, Some(moved(1, Some(2)))),
            (4, 1, false, Some(moved(4, None))),
            (4, 1, true, Some(moved(4, Some(1)))),
            (2, 4, true, Some(moved(2, Some(4)))),
            // Where it is already.
            (2, 1, true, None),
            (2, 2, true, None),
            (2, 3, false, None),
        ] {
            let r = row(&app, onto);
            let to = egui::pos2(r.left() + 20.0, if lower { r.bottom() } else { r.top() });
            drag(&mut app, id, to);
            assert_eq!(app.sent(), [], "{id} onto {onto}: nothing before it is dropped");
            app.harness.drop_at(to);
            app.harness.run();
            assert_eq!(app.sent(), asked.into_iter().collect::<Vec<_>>(), "{id} onto {onto}");
        }
    }

    /// Those who may not edit the playlist, and anyone while there is no connection; also
    /// when that comes in the middle of it.
    #[test]
    fn an_item_is_not_dragged_without_the_right_to() {
        use sppy_client_core::api::ConnState;
        let (_, may) = films(3, ControlMode::Everyone);
        let (_, may_not) = films(3, ControlMode::HostOnly);
        let connection = ConnState::Reconnecting { attempt: 1, refused: None };
        let offline = Snapshot { connection, ..may.clone() };
        for (before, during) in [(&may_not, &may_not), (&offline, &offline), (&may, &may_not)] {
            let (mut app, _) = films(3, ControlMode::Everyone);
            app.show(before.clone());
            let to = row(&app, 3).left_bottom() + egui::vec2(20.0, 0.0);
            drag(&mut app, 1, to);
            app.show(during.clone());
            app.harness.drop_at(to);
            app.harness.run();
            assert_eq!(app.sent(), []);
        }
    }

    #[test]
    fn a_drag_is_given_up_with_escape_or_beside_the_list() {
        let (mut app, _) = films(3, ControlMode::Everyone);
        let to = row(&app, 3).left_bottom() + egui::vec2(20.0, 0.0);
        drag(&mut app, 1, to);
        app.harness.key_press(egui::Key::Escape);
        app.harness.run();
        app.harness.drop_at(to);
        app.harness.run();
        assert_eq!(app.sent(), []);
        let beside = egui::pos2(20.0, to.y);
        drag(&mut app, 1, beside);
        app.harness.drop_at(beside);
        app.harness.run();
        assert_eq!(app.sent(), []);
    }

    #[test]
    fn enter_adds_the_link() {
        let (mut app, _) = films(1, ControlMode::Everyone);
        for (typed, added) in [("not a link", false), ("https://example.org/v", true)] {
            app.harness.state_mut().ui.room.url.clear();
            app.harness.run();
            app.harness.get_by_role_and_label(Role::TextInput, "Link to add").focus();
            app.harness.run();
            app.harness.event(egui::Event::Text(typed.into()));
            app.harness.key_press(egui::Key::Enter);
            app.harness.run();
            let link = Source::Url { url: typed.into() };
            let asked = added.then(|| UiCommand::PlaylistAdd(vec![link]));
            assert_eq!(app.sent(), asked.into_iter().collect::<Vec<_>>(), "{typed}");
        }
        // Ready for the next one.
        app.harness.event(egui::Event::Text("https".into()));
        app.harness.run();
        assert_eq!(app.harness.state().ui.room.url, "https");
    }

    #[test]
    fn a_double_click_still_plays_an_item() {
        let (mut app, _) = films(3, ControlMode::Everyone);
        let pos = row(&app, 2).center();
        app.harness.hover_at(pos);
        app.harness.run();
        // All in one frame: those of a test are too far apart for a double click.
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let clicks = [true, false, true, false].map(button);
        app.harness.input_mut().events.extend(clicks);
        app.harness.run();
        assert_eq!(app.sent(), [UiCommand::PlaylistSelect(ItemId(2))]);
    }

    /// How many rows are drawn changes, with the list and with the window: what stands below
    /// them must stay the same to egui.
    #[test]
    fn the_link_field_keeps_the_keyboard_whatever_rows_are_in_view() {
        let (mut app, _) = films(60, ControlMode::Everyone);
        let over = egui::pos2(600.0, 500.0);
        app.scroll(over, -1e6);
        app.harness.get_by_label("Link to add").click();
        app.harness.run();
        let focused = |app: &crate::testing::TestApp| app.harness.ctx.memory(|m| m.focused());
        let field = focused(&app);
        assert!(field.is_some(), "it has the keyboard to begin with");
        for _ in 0..5 {
            app.scroll(over, 12.0);
            assert_eq!(focused(&app), field);
        }
        app.scroll(over, -1e6);
        app.harness.set_size(egui::vec2(980.0, 520.0));
        app.harness.run();
        assert_eq!(focused(&app), field);
    }

    /// A place out of view is reached by holding the item at the edge.
    #[test]
    fn a_long_list_scrolls_under_a_dragged_item() {
        let (mut app, _) = films(60, ControlMode::Everyone);
        assert!(app.harness.query_by_label("Film 60").is_none(), "it is in view");
        let from = row(&app, 2).center();
        app.harness.drag_at(from);
        app.harness.step();
        let edge = egui::pos2(from.x, 600.0);
        app.harness.hover_at(edge);
        for _ in 0..600 {
            app.harness.step();
        }
        assert!(row(&app, 60).bottom() < 640.0, "{:?}", row(&app, 60));
        app.harness.drop_at(edge);
        app.harness.run();
        assert!(matches!(
            app.sent()[..],
            [UiCommand::PlaylistMove { item_id: ItemId(2), after: Some(ItemId(40..)) }]
        ));
    }
}

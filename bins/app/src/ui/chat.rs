//! Chat and the event log in one list (events can be hidden), plus the input line.

use sppy_client_core::api::UiCommand;

use super::theme;
use crate::app::{LogKind, SppyApp};

pub fn show(app: &mut SppyApp, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        theme::section(ui, "Chat");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.checkbox(&mut app.ui.show_events, egui::RichText::new("events").small());
        });
    });
    let input_height = 40.0;
    egui::Frame::new()
        .fill(ui.visuals().panel_fill)
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height((ui.available_height() - input_height).max(80.0))
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for e in app.ui.log.iter() {
                        match e.kind {
                            LogKind::Chat => {
                                let text = e.display();
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    match text.split_once(": ") {
                                        Some((nick, msg)) => {
                                            ui.label(
                                                egui::RichText::new(format!("{nick}  "))
                                                    .strong()
                                                    .color(theme::ACCENT),
                                            );
                                            ui.label(msg);
                                        }
                                        None => {
                                            ui.label(text);
                                        }
                                    }
                                });
                            }
                            LogKind::Notice if app.ui.show_events => {
                                ui.label(
                                    egui::RichText::new(e.display()).small().color(theme::MUTED),
                                );
                            }
                            LogKind::Motd => {
                                ui.add(egui::Label::new(
                                    egui::RichText::new(e.display()).italics().color(theme::ACCENT),
                                ));
                            }
                            LogKind::Error => {
                                ui.colored_label(ui.visuals().error_fg_color, e.display());
                            }
                            LogKind::Notice => {}
                        }
                    }
                });
        });
    ui.add_space(6.0);
    let r = ui.add(
        egui::TextEdit::singleline(&mut app.ui.chat)
            .hint_text("Message…")
            .margin(egui::Margin::symmetric(10, 6))
            .desired_width(f32::INFINITY),
    );
    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        let text = app.ui.chat.trim().to_owned();
        if !text.is_empty() {
            app.send(UiCommand::Chat(text));
        }
        app.ui.chat.clear();
        r.request_focus();
    }
}

#[cfg(test)]
mod tests {
    use egui_kittest::kittest::Queryable;
    use sppy_client_core::api::{ConnState, Snapshot, UiEvent};
    use sppy_proto::*;

    use crate::testing;

    /// The server's greeting stays in view even with the events hidden.
    #[test]
    fn the_message_of_the_day_is_in_the_chat() {
        let mut app = testing::app(testing::config());
        app.harness.state_mut().ui.show_events = false;
        let room = RoomState {
            room_id: RoomId::main(),
            participants: vec![],
            control_mode: ControlMode::Everyone,
            lag_policy: LagPolicy::default(),
            ready_check: false,
            repeat: Repeat::Off,
            settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
        };
        let snap = Snapshot {
            connection: ConnState::Connected,
            me: Some(ParticipantId(1)),
            room: Some(room),
            ..Snapshot::default()
        };
        app.ends.state.send(snap).unwrap();
        app.ends.events.send(UiEvent::Motd("Movie night at 9".into())).unwrap();
        app.harness.run();
        app.harness.get_by_label("Movie night at 9");
    }

    fn said(lines: &[&str]) -> Vec<ChatMessage> {
        let line = |text: &&str| ChatMessage {
            from: ParticipantId(2),
            nickname: "bob".into(),
            text: (*text).into(),
        };
        lines.iter().map(line).collect()
    }

    /// Join a room whose chat has `chat` in it.
    fn join(app: &mut testing::TestApp, me: u64, chat: &[&str]) {
        app.ends.events.send(UiEvent::ChatHistory(said(chat))).unwrap();
        app.show(testing::in_room(me, "bob"));
    }

    fn log(app: &testing::TestApp) -> Vec<String> {
        app.harness.state().ui.log.iter().map(|e| e.text.clone()).collect()
    }

    /// The chat of the room one is in, and of no other: not of the one left before.
    #[test]
    fn each_room_has_its_own_chat() {
        let mut app = testing::app(testing::config());
        join(&mut app, 1, &["hello from room one"]);
        app.harness.get_by_label_contains("hello from room one");
        app.show(Snapshot::default());
        join(&mut app, 1, &["hello from room two"]);
        app.harness.get_by_label_contains("hello from room two");
        assert!(app.harness.query_by_label_contains("hello from room one").is_none());
    }

    /// Joined again (the old session had expired, or the connection was lost): what was said
    /// meanwhile is added, what is there already is not shown twice.
    #[test]
    fn joining_again_adds_only_what_was_missed() {
        let mut app = testing::app(testing::config());
        join(&mut app, 1, &["one", "two"]);
        join(&mut app, 3, &["two", "three"]);
        join(&mut app, 3, &["two", "three", "four"]);
        assert_eq!(log(&app), ["bob: one", "bob: two", "bob: three", "bob: four"]);
    }

    /// Written before the window drew a frame of the room (it was hidden).
    #[test]
    fn a_line_written_right_after_joining_is_shown_once_and_last() {
        let mut app = testing::app(testing::config());
        join(&mut app, 1, &["one", "two"]);
        app.ends.events.send(UiEvent::ChatHistory(said(&["one", "two", "three"]))).unwrap();
        app.ends.events.send(UiEvent::Chat(said(&["four"]).remove(0))).unwrap();
        app.show(testing::in_room(3, "bob"));
        assert_eq!(log(&app), ["bob: one", "bob: two", "bob: three", "bob: four"]);
    }
}

//! UI panels.

pub mod about;
pub mod args;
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
use sppy_client_core::api::{LinkQuestion, Snapshot, UiCommand};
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
                    // Cut to the room the button leaves (the whole text on hover).
                    let room = (ui.available_width() - 28.0).max(0.0);
                    let text = egui::RichText::new(err).color(ui.visuals().error_fg_color);
                    ui.scope(|ui| {
                        ui.set_max_width(room);
                        ui.add(egui::Label::new(text).truncate()).on_hover_text(err);
                    });
                    if theme::icon(ui, "✕", "Dismiss") {
                        app.ui.last_error = None;
                    }
                } else if let Some(e) = app.ui.log.last_notice() {
                    let text = egui::RichText::new(e.display()).small().color(theme::MUTED);
                    ui.add(egui::Label::new(text).truncate());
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
    if let Some(why) = &snap.broken {
        theme::callout(ui, RED, |ui| {
            // Before the reason: that may be long, and the banners scroll in a small window.
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(RED, "Your player could not open this video.");
                if ui
                    .add_enabled(snap.connected(), egui::Button::new("Try again"))
                    .on_hover_text("Open it once more, only for you")
                    .clicked()
                {
                    app.send(UiCommand::RetryItem);
                }
            });
            ui.colored_label(RED, why);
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
            // An id for each link: should the server put another one in its place, a click
            // that began on this one is not for that.
            ui.push_id(q.link.as_str(), |ui| link_question(app, ui, q));
        });
    }
    if let (Some(room), Some(wait)) = (&snap.room, snap.playback.as_ref().and_then(|p| p.wait())) {
        theme::callout(ui, YELLOW, |ui| {
            if !snap.connected() {
                ui.disable();
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(waiting_line(wait, room, &snap.progress, snap.me, &snap.laggards));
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
                    if ui.add_enabled(snap.connected(), egui::Button::new("Don't wait")).clicked() {
                        app.send(UiCommand::SetWait(hint.participant_id, false));
                    }
                    if ui.button("Keep waiting").clicked() {
                        app.send(UiCommand::DismissDelayHint);
                    }
                })
            });
        });
    }
    if app.host().is_some() && app.config.host.media.is_empty() {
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

fn link_question(app: &mut SppyApp, ui: &mut egui::Ui, q: &LinkQuestion) {
    let host = q.link.host();
    ui.label(format!(
        "{} added a link to {host}. Your player will connect to that site.",
        q.added_by
    ));
    // On one line: the buttons must stay in view in a small window.
    let link = egui::RichText::new(q.link.as_str()).small().color(theme::MUTED);
    ui.add(egui::Label::new(link).truncate());
    ui.horizontal_wrapped(|ui| {
        if ui.add(theme::primary("Play")).on_hover_text("Open this link once").clicked() {
            app.send(UiCommand::AllowLink(q.link.clone()));
        }
        // Its videos play anyway: this link is asked about because it may lead elsewhere.
        if !sppy_client_core::media::is_known_site(host)
            && ui
                .button(format!("Always allow {host}"))
                .on_hover_text("Open links to this site without asking (Settings)")
                .clicked()
        {
            app.trust_site(host);
        }
        if ui.button("Skip").on_hover_text("The room goes on without you").clicked() {
            app.send(UiCommand::SkipLink(q.item_id));
        }
    });
}

#[cfg(test)]
mod tests {
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use sppy_proto::*;

    /// The waiting line, as `me` (participant 1) sees it, with a second participant.
    fn waiting(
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
            let mut h = waiting(true, WaitReason::ItemStart, ready, true, true);
            h.get_by_role_and_label(Role::CheckBox, "I'm ready").click();
            h.run();
            assert_eq!(h.state(), &[!ready]);
        }
    }

    #[test]
    fn no_ready_tick_when_there_is_nothing_to_tick() {
        use WaitReason::{ItemStart, Stalled};
        for (case, check, reason, alone, waited_for) in [
            ("no ready check", false, ItemStart, false, true),
            ("a stall", true, Stalled, false, true),
            ("alone: the item starts once loaded", true, ItemStart, true, true),
            ("not waited for: my player is closed, say", true, ItemStart, false, false),
        ] {
            let h = waiting(check, reason, false, !alone, waited_for);
            assert_eq!(h.query_all_by_role(Role::CheckBox).count(), 0, "{case}");
        }
    }
}

#[cfg(test)]
mod status_tests {
    use egui_kittest::kittest::Queryable;
    use sppy_client_core::api::UiEvent;

    use crate::testing;

    /// The more people a room waits for, the higher the waiting line: it must not push the
    /// player's buttons out of the window.
    #[test]
    fn the_buttons_stay_in_view_however_many_are_waited_for() {
        use sppy_proto::*;
        for (width, height, people) in [(640.0, 420.0, 6), (980.0, 640.0, 12)] {
            let mut app = testing::app(testing::config());
            app.harness.set_size(egui::vec2(width, height));
            let mut snap = testing::in_room(1, "bob");
            let room = snap.room.as_mut().unwrap();
            let other = room.participants[1].clone();
            room.participants.extend((3..=people).map(|id| Participant {
                id: ParticipantId(id),
                nickname: format!("Participant {id}"),
                ..other.clone()
            }));
            for p in &mut room.participants[1..] {
                p.status = PlayerReport::Loading;
            }
            snap.playlist = vec![Item {
                item_id: ItemId(1),
                source: Source::Url { url: "https://example.org/v".into() },
                title: "Film".into(),
                duration_ms: Some(3_600_000),
                added_by: ParticipantId(2),
                subtitles: vec![],
                fingerprint: None,
                watched: false,
            }];
            let waiting_for = (2..=people).map(ParticipantId).collect();
            let wait = Wait { reason: WaitReason::ItemStart, waiting_for, then_play: true };
            snap.playback = Some(PlaybackState {
                run: RunId(1),
                item_id: Some(ItemId(1)),
                stage: Stage::Waiting(wait),
                position_ms: 0,
                at_server_ms: 0,
                speed: 1.0,
                cause: None,
            });
            app.show(snap);
            // Down to the last of them by scrolling.
            let last = format!("Don't wait for Participant {people}");
            app.harness.get_by_label(&last).scroll_to_me();
            app.harness.run();
            let window = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
            for label in ["Pause", "From the start", "Position", &last] {
                let rect = app.harness.get_by_label(label).rect();
                assert!(window.contains_rect(rect), "{width}, {people}: {label} {rect:?}");
            }
        }
    }

    /// yt-dlp's errors are long, and so is the one about a client.toml that cannot be read.
    #[test]
    fn a_long_error_leaves_its_dismiss_button_and_the_version_in_view() {
        let mut app = testing::app(testing::config());
        app.harness.set_size(egui::vec2(640.0, 420.0));
        let error = "The player could not open the media: yt-dlp says a lot about it. ".repeat(5);
        app.ends.events.send(UiEvent::Error(error.clone())).unwrap();
        app.harness.run();
        let text = app.harness.get_by_label(&error).rect();
        let dismiss = app.harness.get_by_label("✕").rect();
        let version = app.harness.get_by_label_contains("protocol v").rect();
        assert!(text.right() <= dismiss.left(), "{text:?} {dismiss:?}");
        assert!(dismiss.right() <= version.left(), "{dismiss:?} {version:?}");
        app.harness.get_by_label("✕").click();
        app.harness.run();
        assert!(app.harness.query_by_label(&error).is_none());
    }

    #[test]
    fn a_player_that_opened_after_all_is_no_longer_said_to_be_missing() {
        let mut app = testing::app(testing::config());
        app.show(testing::in_room(1, "bob"));
        app.ends.events.send(UiEvent::PlayerUnavailable("mpv not found".into())).unwrap();
        app.harness.run();
        app.harness.get_by_label("Try again");
        app.show(sppy_client_core::api::Snapshot {
            player_open: true,
            ..testing::in_room(1, "bob")
        });
        assert!(app.harness.query_by_label("Try again").is_none());
    }

    #[test]
    fn a_video_that_did_not_open_can_be_tried_again() {
        use sppy_client_core::api::{Snapshot, UiCommand};
        let mut app = testing::app(testing::config());
        let broken = Some("yt-dlp: Video unavailable".to_owned());
        app.show(Snapshot { broken, player_open: true, ..testing::in_room(1, "bob") });
        app.harness.get_by_label_contains("Video unavailable");
        app.sent();
        app.harness.get_by_label("Try again").click();
        app.harness.run();
        assert_eq!(app.sent(), [UiCommand::RetryItem]);
        app.show(Snapshot { player_open: true, ..testing::in_room(1, "bob") });
        assert!(app.harness.query_by_label("Try again").is_none());
    }

    /// The banners scroll in a small window: the button must not be below what is shown.
    #[test]
    fn a_video_can_be_tried_again_in_a_small_window_however_long_the_reason() {
        use sppy_client_core::api::{Snapshot, UiCommand};
        let mut app = testing::app(testing::config());
        app.harness.set_size(egui::vec2(640.0, 420.0));
        let why = "yt-dlp: [youtube] dQw4w9WgXcQ: Sign in to confirm you're not a bot. Use \
                   --cookies-from-browser or --cookies for the authentication. See \
                   https://github.com/yt-dlp/yt-dlp/wiki/FAQ#how-do-i-pass-cookies-to-yt-dlp for…";
        let broken = Some(why.to_owned());
        app.show(Snapshot { broken, player_open: true, ..testing::in_room(1, "bob") });
        app.sent();
        app.harness.get_by_label("Try again").click();
        app.harness.run();
        assert_eq!(app.sent(), [UiCommand::RetryItem]);
    }

    /// The status line says the same as the banner, and goes with it.
    #[test]
    fn the_error_of_a_video_or_player_goes_once_it_opened() {
        use sppy_client_core::api::Snapshot;
        let opened = || Snapshot { player_open: true, ..testing::in_room(1, "bob") };
        let mut app = testing::app(testing::config());
        let text = "The player could not open the media: gone";
        app.ends.events.send(UiEvent::Error(text.into())).unwrap();
        app.show(Snapshot { broken: Some("gone".into()), ..opened() });
        assert_eq!(app.harness.state().ui.last_error.as_deref(), Some(text));
        app.show(opened());
        assert_eq!(app.harness.state().ui.last_error, None);

        app.ends.events.send(UiEvent::PlayerUnavailable("mpv not found".into())).unwrap();
        app.show(testing::in_room(1, "bob"));
        assert!(app.harness.state().ui.last_error.is_some());
        app.show(opened());
        assert_eq!(app.harness.state().ui.last_error, None);

        // Another error is not theirs to take away.
        app.show(Snapshot { broken: Some("gone".into()), ..opened() });
        app.ends.events.send(UiEvent::Error("Not allowed".into())).unwrap();
        app.show(opened());
        assert_eq!(app.harness.state().ui.last_error.as_deref(), Some("Not allowed"));
    }

    /// The first try to join does not get through and is given up: there is no room to leave.
    #[test]
    fn the_waiting_invite_link_is_not_told_of_after_a_try_given_up() {
        use sppy_client_core::api::{ConnState, Snapshot};
        let mut app = testing::app(testing::config());
        let connection = ConnState::Reconnecting { attempt: 1, refused: None };
        app.show(Snapshot { connection, ..Snapshot::default() });
        app.harness.state_mut().ui.invite_received = Some("sppys://example.org/x".into());
        app.harness.run();
        app.show(Snapshot::default());
        assert!(app.harness.query_by_label_contains("An invite link to").is_none());
    }

    /// It said to leave the room: the link is in the join form.
    #[test]
    fn the_waiting_invite_link_is_not_told_of_in_the_next_room() {
        let mut app = testing::app(testing::config());
        app.show(testing::in_room(1, "bob"));
        app.harness.state_mut().ui.invite_received = Some("sppys://example.org/x".into());
        app.harness.run();
        app.harness.get_by_label_contains("An invite link to example.org");
        app.show(sppy_client_core::api::Snapshot::default());
        app.show(testing::in_room(1, "ann"));
        assert!(app.harness.query_by_label_contains("An invite link to").is_none());
    }

    /// It is about this try: the nickname and the server are not remembered.
    #[test]
    fn a_config_that_cannot_be_saved_is_told_when_joining_and_when_hosting() {
        for button in ["Connect", "Become host"] {
            let mut config = testing::config();
            config.nickname = "Jack".into();
            let mut app = testing::app(config);
            // A folder in its place: nothing can be written there.
            let file = app.harness.state().paths.config_file.clone();
            let _ = std::fs::remove_file(&file);
            std::fs::create_dir_all(file.join("in the way")).unwrap();
            app.harness.state_mut().ui.address = "sppys://watch.example.org/T".into();
            app.harness.state_mut().ui.nickname = "Bob".into();
            app.harness.run();
            app.harness.get_by_role_and_label(egui::accesskit::Role::Button, button).click();
            app.harness.run();
            if button == "Become host" {
                app.wait_for("the host to join", |c| {
                    matches!(c, sppy_client_core::api::UiCommand::BecomeHostConnect { .. })
                        .then_some(())
                });
            }
            assert!(app.harness.state().ui.last_error.is_some(), "{button}");
        }
    }

    /// What went wrong in the last room is not about the next one.
    #[test]
    fn an_error_goes_with_the_next_try_to_join() {
        let mut config = testing::config();
        config.nickname = "Jack".into();
        let mut app = testing::app(config);
        app.ends.events.send(UiEvent::Error("The media is gone".into())).unwrap();
        app.harness.state_mut().ui.address = "sppys://watch.example.org/T".into();
        app.harness.run();
        app.harness.get_by_label("The media is gone");
        app.harness.get_by_label("Connect").click();
        app.harness.run();
        assert!(app.harness.query_by_label("The media is gone").is_none());
    }

    #[test]
    fn a_long_notice_stays_on_the_status_line() {
        let mut app = testing::app(testing::config());
        app.harness.set_size(egui::vec2(640.0, 420.0));
        app.harness.run();
        let version = app.harness.get_by_label_contains("protocol v").rect();
        for text in ["A long film name. ".repeat(20), "First line\n".repeat(6)] {
            app.ends.events.send(UiEvent::Notice(text.clone())).unwrap();
            app.harness.run();
            assert_eq!(app.harness.get_by_label_contains("protocol v").rect(), version);
            let notice = app.harness.get_by_label_contains(text.lines().next().unwrap()).rect();
            assert!(notice.left() >= 0.0 && notice.right() <= version.left(), "{notice:?}");
            assert!(notice.height() < 2.0 * version.height(), "{notice:?}");
        }
    }
}

#[cfg(test)]
mod link_tests {
    use egui_kittest::kittest::Queryable;
    use sppy_client_core::api::{LinkQuestion, Snapshot, UiCommand};
    use sppy_common::weblink::WebLink;
    use sppy_proto::ItemId;

    use crate::testing;

    fn link(url: &str) -> WebLink {
        WebLink::parse(url).unwrap()
    }

    fn asked(url: &str) -> Snapshot {
        let question = LinkQuestion { item_id: ItemId(1), link: link(url), added_by: "bob".into() };
        Snapshot { link_question: Some(question), ..testing::in_room(1, "bob") }
    }

    #[test]
    fn the_question_shows_the_link_it_is_about() {
        let mut app = testing::app(testing::config());
        app.show(asked("http://192.168.1.1/reboot?now=1"));
        app.harness.get_by_label("http://192.168.1.1/reboot?now=1");
    }

    /// The banners scroll in a small window: the last button must not be below what is shown.
    #[test]
    fn a_long_link_can_be_skipped_in_a_small_window() {
        let mut app = testing::app(testing::config());
        app.harness.set_size(egui::vec2(640.0, 420.0));
        app.show(asked(&format!("https://nice.example/{}/end", "a".repeat(4000))));
        let shown = app.harness.get_by_label_contains("https://nice.example/aaa");
        assert!(shown.rect().right() <= 640.0, "{:?}", shown.rect());
        app.sent();
        app.harness.get_by_label("Skip").click();
        app.harness.run();
        assert_eq!(app.sent(), [UiCommand::SkipLink(ItemId(1))]);
    }

    /// The server puts another link in its place between the press and the release.
    #[test]
    fn a_click_is_for_the_link_it_was_pressed_on() {
        for label in ["Play", "Always allow nice.example"] {
            let mut app = testing::app(testing::config());
            app.show(asked("https://nice.example/film"));
            let pos = app.harness.get_by_label(label).rect().center();
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            app.harness.event(egui::Event::PointerMoved(pos));
            app.harness.event(button(true));
            app.harness.step();
            app.ends.state.send(asked("https://evil.example/film")).unwrap();
            app.harness.step();
            app.harness.step();
            app.harness.event(button(false));
            app.harness.run();
            let sent = app.sent();
            assert!(
                !sent
                    .iter()
                    .any(|c| matches!(c, UiCommand::AllowLink(_) | UiCommand::SetTrustedSites(_))),
                "{sent:?}"
            );
        }
    }

    /// It would open every link there, also one that leads elsewhere.
    #[test]
    fn a_known_site_is_not_offered_to_be_trusted() {
        let mut app = testing::app(testing::config());
        app.show(asked("https://www.twitch.tv/a?b.example/c"));
        app.harness.get_by_label("Skip");
        assert!(app.harness.query_by_label_contains("Always allow").is_none());
    }
}

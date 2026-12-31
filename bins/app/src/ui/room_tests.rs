//! What was typed, asked and looked for in one room is not there in the next.

use egui::accesskit::Role;
use egui_kittest::kittest::{NodeT, Queryable};
use sppy_client_core::api::{ConnState, ServerFolders, Snapshot, UiCommand};
use sppy_proto::{FolderAdding, MediaFolder, ParticipantId, PlaybackState, RunId, Stage};

use crate::app::Tab;
use crate::testing::{self, TestApp};

/// As `me` with `other`, before anything is played.
fn room(other: &str) -> Snapshot {
    let playback = PlaybackState {
        run: RunId(0),
        item_id: None,
        stage: Stage::Empty,
        position_ms: 0,
        at_server_ms: 0,
        speed: 1.0,
        cause: None,
    };
    Snapshot { playback: Some(playback), ..testing::in_room(1, other) }
}

fn next_room(app: &mut TestApp, next: Snapshot) {
    app.show(Snapshot::default());
    app.show(next);
}

fn field(app: &TestApp, label: &str) -> String {
    let field = app.harness.get_by_role_and_label(Role::TextInput, label);
    field.accesskit_node().value().unwrap_or_default()
}

#[test]
fn what_was_typed_in_a_room_stays_out_of_the_next() {
    let mut app = testing::app(testing::config());
    app.show(room("bob"));
    for (label, text) in [("Message", "bob, wait"), ("Link to add", "https://example.org/v")] {
        app.harness.get_by_role_and_label(Role::TextInput, label).focus();
        app.harness.run();
        app.harness.get_by_role_and_label(Role::TextInput, label).type_text(text);
        app.harness.run();
        assert_eq!(field(&app, label), text);
    }
    // The connection comes and goes, the room is the same.
    let connection = ConnState::Reconnecting { attempt: 1, refused: None };
    app.show(Snapshot { connection, ..room("bob") });
    app.show(room("bob"));
    assert_eq!(field(&app, "Message"), "bob, wait");
    next_room(&mut app, room("ann"));
    assert_eq!(field(&app, "Message"), "");
    assert_eq!(field(&app, "Link to add"), "");
    // Nor does Ctrl+Z bring it back.
    for label in ["Message", "Link to add"] {
        app.harness.get_by_role_and_label(Role::TextInput, label).focus();
        app.harness.run();
        app.harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
        app.harness.run();
        assert_eq!(field(&app, label), "");
    }
}

/// The server never let me in: the top bar is there all the same while it is tried.
#[test]
fn what_was_typed_goes_with_a_try_given_up() {
    let mut app = testing::app(testing::config());
    let connection = ConnState::Reconnecting { attempt: 1, refused: None };
    app.show(Snapshot { connection, ..Snapshot::default() });
    app.harness.state_mut().ui.room.custom_host = Some("box.exam".into());
    app.harness.run();
    app.show(Snapshot::default());
    assert_eq!(app.harness.state().ui.room.custom_host, None);
}

/// The next library would look as if most of it were missing.
#[test]
fn a_search_ends_with_the_room() {
    let library = || Snapshot {
        library: Some(std::sync::Arc::new(vec![sppy_proto::LibraryNode::Dir {
            name: "Films".into(),
            children: vec![],
        }])),
        ..room("bob")
    };
    let mut app = testing::app(testing::config());
    app.harness.state_mut().ui.tab = Tab::Library;
    app.show(library());
    let search = |app: &TestApp| {
        app.harness
            .get_all_by_role(Role::TextInput)
            .map(|n| n.rect())
            .min_by(|a, b| a.top().total_cmp(&b.top()))
    };
    let at = search(&app).expect("the search field").center();
    app.harness.hover_at(at);
    app.harness.drag_at(at);
    app.harness.drop_at(at);
    app.harness.run();
    app.harness.event(egui::Event::Text("no such film".into()));
    app.harness.run();
    app.harness.get_by_label("Nothing found.");
    next_room(&mut app, library());
    app.harness.get_by_label_contains("Films");
    assert!(app.harness.query_by_label("Nothing found.").is_none());
}

/// Two servers may share a folder of the same name: "Yes" was meant for the one before.
#[test]
fn the_question_to_stop_sharing_a_folder_ends_with_the_room() {
    let films = || {
        let films =
            MediaFolder { name: "Films".into(), path: "/srv/films".into(), available: true };
        let folders =
            ServerFolders { folders: vec![films], editable: true, adding: FolderAdding::Anywhere };
        Snapshot { is_host: true, server_folders: Some(folders), ..room("bob") }
    };
    let mut app = testing::app(testing::config());
    app.harness.set_size(egui::vec2(980.0, 2000.0));
    app.harness.state_mut().ui.settings_open = true;
    app.show(films());
    app.harness.get_by_label("/srv/films").scroll_to_me();
    app.harness.run();
    let name = app.harness.get_by_label("/srv/films").rect();
    let crosses = app.harness.get_all_by_role_and_label(Role::Button, "✕");
    let cross = crosses.min_by(|a, b| {
        let off = |r: egui::Rect| (r.center().y - name.center().y).abs();
        off(a.rect()).total_cmp(&off(b.rect()))
    });
    cross.expect("a button for the folder").click();
    app.harness.run();
    app.harness.get_by_label("Stop sharing Films for everyone?");
    next_room(&mut app, films());
    app.harness.get_by_label("/srv/films");
    assert!(app.harness.query_by_label("Stop sharing Films for everyone?").is_none());
}

/// Ticked for someone else, or in another room, it would lock out guests nobody meant to.
#[test]
fn the_tick_to_change_the_link_is_about_one_kick() {
    let ask = |app: &mut TestApp| {
        app.harness.get_by_role_and_label(Role::Button, "⋯").click();
        app.harness.run();
        app.harness.get_by_role_and_label(Role::Button, "Remove from the room…").click();
        app.harness.run();
    };
    let host = || Snapshot { is_host: true, ..room("bob") };
    for leave in [true, false] {
        let mut app = testing::app(testing::config());
        app.show(host());
        ask(&mut app);
        app.harness.get_by_role_and_label(Role::CheckBox, "Also change the invite link").click();
        app.harness.run();
        if leave {
            next_room(&mut app, host());
        } else {
            app.harness.get_by_role_and_label(Role::Button, "Cancel").click();
            app.harness.run();
        }
        app.sent();
        ask(&mut app);
        app.harness.get_by_role_and_label(Role::Button, "Remove").click();
        app.harness.run();
        let sent = app.sent();
        assert!(sent.contains(&UiCommand::Kick(ParticipantId(2))), "{sent:?}");
        assert!(!sent.contains(&UiCommand::RotateInvite), "left: {leave}, {sent:?}");
    }
}

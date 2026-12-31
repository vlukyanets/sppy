//! The cards about shared folders: this machine's, and those of a server elsewhere.

use std::path::Path;

use sppy_client_core::api::{ServerFolders, UiCommand};
use sppy_common::config::MediaRoot;
use sppy_common::folders;
use sppy_proto::{FolderAdding, MediaFolderProblem};

use super::fields::path_label;
use super::{Asked, Edited};
use crate::app::RoomUi;
use crate::ui::{RED, theme};

/// `may_pick`: no other window to pick something is open. `found`: how many videos are in
/// the folders, once that is known.
pub(super) fn card(
    ui: &mut egui::Ui,
    edited: &mut Edited,
    may_pick: bool,
    found: Option<usize>,
    asked: &mut Asked,
) {
    let c = &mut edited.config;
    let about = "Videos here play from your disk instead of being downloaded. When you \
                         host, everyone sees them in the Library under the name on the left.";
    theme::card(ui, "My media folders", Some(about), |ui| {
        let mut remove = None;
        if !c.host.media.is_empty() {
            ui.horizontal(|ui| {
                ui.add_sized(
                    [180.0, 14.0],
                    egui::Label::new(
                        egui::RichText::new("NAME IN LIBRARY").small().color(theme::MUTED),
                    ),
                );
                ui.label(egui::RichText::new("FOLDER").small().color(theme::MUTED));
            });
        }
        for (i, r) in c.host.media.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut r.name)
                        .margin(egui::Margin::symmetric(8, 4))
                        .desired_width(172.0),
                )
                .on_hover_text("How this folder is called in the Library while you host");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("✕").on_hover_text("Remove from the list").clicked() {
                        remove = Some(i);
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        path_label(ui, &r.path.display().to_string());
                    });
                });
            });
        }
        if let Some(i) = remove {
            c.host.media.remove(i);
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            asked.pick_folder =
                ui.add_enabled(may_pick, egui::Button::new("Add folder…")).clicked();
            if ui
                .button("Rescan")
                .on_hover_text("Look through the folders again, e.g. after adding files")
                .clicked()
            {
                asked.rescan = true;
            }
            match found {
                None => theme::muted(ui, "Looking for video files…"),
                Some(n) => theme::muted(ui, &format!("{n} video files found")),
            }
        });
        if let Some(e) = &edited.folder_error {
            ui.colored_label(RED, e);
        }
    });
}

/// The folder picked as one to share, or why it cannot be.
pub(super) fn folder_to_share(shared: &[MediaRoot], path: &Path) -> Result<MediaRoot, String> {
    if path.to_str().is_none() {
        return Err("This folder's path is not valid Unicode: rename it to share it".into());
    }
    folders::new_folder(shared, path, None).map_err(|e| match e {
        MediaFolderProblem::AlreadyShared => "This folder is already in the list".into(),
        _ => "Cannot read this folder".into(),
    })
}

/// The folders of the server we are the host of (it runs elsewhere): paths on that machine.
pub(super) fn server_folders(
    room: &mut RoomUi,
    send: &dyn Fn(UiCommand),
    ui: &mut egui::Ui,
    server: &ServerFolders,
    connected: bool,
) {
    let about = "What the server shares with everyone. Paths are on the server's machine.";
    theme::card(ui, "Server folders", Some(about), |ui| {
        server_folder_list(room, send, ui, server, connected)
    });
}

fn server_folder_list(
    room: &mut RoomUi,
    send: &dyn Fn(UiCommand),
    ui: &mut egui::Ui,
    server: &ServerFolders,
    connected: bool,
) {
    for f in &server.folders {
        ui.horizontal(|ui| {
            if server.editable
                && room.confirm_unshare.as_deref() != Some(f.name.as_str())
                && ui.button("✕").on_hover_text("Stop sharing this folder").clicked()
            {
                room.confirm_unshare = Some(f.name.clone());
            }
            ui.strong(&f.name);
            if !f.available {
                ui.colored_label(RED, "not found on the server");
            }
            path_label(ui, &f.path);
        });
        if server.editable && room.confirm_unshare.as_deref() == Some(f.name.as_str()) {
            ui.horizontal(|ui| {
                ui.label(format!("Stop sharing {} for everyone?", f.name));
                if ui.add_enabled(connected, egui::Button::new("Yes")).clicked() {
                    send(UiCommand::RemoveServerFolder { name: f.name.clone() });
                    room.confirm_unshare = None;
                }
                if ui.button("No").clicked() {
                    room.confirm_unshare = None;
                }
            });
        }
    }
    if !server.editable {
        ui.weak("Changing them from the app is turned off in the server's server.toml.");
        return;
    }
    let hint = match &server.adding {
        FolderAdding::NoMediaRoot => {
            ui.weak("To share more folders from here, set media_root in the server's server.toml.");
            return;
        }
        FolderAdding::Within { root } => {
            ui.weak(format!("New folders must be inside {root}"));
            std::path::Path::new(root).join("Movies").to_string_lossy().into_owned()
        }
        FolderAdding::Anywhere => "/srv/media/Movies".to_owned(),
    };
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut room.server_folder_path)
                .hint_text(hint)
                .desired_width(220.0),
        );
        ui.add(
            egui::TextEdit::singleline(&mut room.server_folder_name)
                .hint_text("Name (optional)")
                .desired_width(110.0),
        );
        let path = room.server_folder_path.trim().to_owned();
        if ui
            .add_enabled(connected && !path.is_empty(), egui::Button::new("Share"))
            .on_hover_text("Share this folder of the server's machine")
            .clicked()
        {
            let name = Some(room.server_folder_name.trim().to_owned()).filter(|n| !n.is_empty());
            send(UiCommand::AddServerFolder { path, name });
            room.server_folder_path.clear();
            room.server_folder_name.clear();
        }
    });
}

#[cfg(test)]
mod tests {
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};
    use sppy_client_core::api::Snapshot;

    use super::*;

    /// client.toml is text: such a path cannot be written into it.
    #[cfg(unix)]
    #[test]
    fn a_folder_whose_name_is_not_unicode_is_refused() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let odd = dir.path().join(std::ffi::OsStr::from_bytes(b"vid\xe9os"));
        std::fs::create_dir(&odd).unwrap();
        let refused = folder_to_share(&[], &odd).unwrap_err();
        assert!(refused.contains("rename"), "{refused}");
        assert!(folder_to_share(&[], dir.path()).is_ok());
    }

    /// The request would be dropped, and the path typed gone with it.
    #[test]
    fn a_folder_of_the_server_is_not_shared_without_a_connection() {
        use sppy_client_core::api::ConnState;
        let mut app = crate::testing::app(crate::testing::config());
        app.harness.set_size(egui::vec2(980.0, 2000.0));
        app.harness.state_mut().ui.settings_open = true;
        app.harness.state_mut().ui.room.server_folder_path = "/srv/films".into();
        let folders =
            ServerFolders { folders: vec![], editable: true, adding: FolderAdding::Anywhere };
        let online = Snapshot {
            is_host: true,
            server_folders: Some(folders),
            ..crate::testing::in_room(1, "bob")
        };
        let connection = ConnState::Reconnecting { attempt: 1, refused: None };
        for (snap, off) in [(online.clone(), false), (Snapshot { connection, ..online }, true)] {
            app.show(snap);
            let share = app.harness.get_by_role_and_label(Role::Button, "Share");
            assert_eq!(share.accesskit_node().is_disabled(), off);
        }
    }

    /// The list of files sends its host here for them.
    #[test]
    fn a_friends_server_has_its_folders_also_while_the_own_one_runs() {
        use sppy_client_core::api::UiCommand;
        let mut app = crate::testing::app(crate::testing::config());
        app.harness.set_size(egui::vec2(980.0, 2000.0));
        app.become_host();
        app.wait_for("the host to join", |c| {
            matches!(c, UiCommand::BecomeHostConnect { .. }).then_some(())
        });
        app.harness.state_mut().ui.settings_open = true;
        let folders =
            ServerFolders { folders: vec![], editable: true, adding: FolderAdding::Anywhere };
        let room = crate::testing::in_room(1, "bob");
        let snap = Snapshot { is_host: true, server_folders: Some(folders), ..room };
        app.show(snap.clone());
        assert!(app.harness.query_by_label("Server folders").is_none(), "they are my own above");
        app.harness.state_mut().ui.address = "sppys://friend.example/x".into();
        app.harness.state_mut().connect();
        app.show(snap);
        assert!(app.harness.query_by_label("Server folders").is_some());
    }
}

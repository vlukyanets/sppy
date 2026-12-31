//! The server's media library: search, tree, add a file or a whole folder.

use egui::collapsing_header::CollapsingState;
use sppy_client_core::api::{LibraryProblem, Snapshot, UiCommand};
use sppy_proto::{LibraryNode, Source};

use super::theme;
use crate::app::SppyApp;
use crate::search::files_under;

fn human_size(bytes: u64) -> String {
    let gb = bytes as f64 / (1u64 << 30) as f64;
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", bytes as f64 / (1u64 << 20) as f64)
    }
}

fn add_files(app: &SppyApp, ids: Vec<sppy_proto::FileId>) {
    if !ids.is_empty() {
        app.send(UiCommand::PlaylistAdd(
            ids.into_iter().map(|file_id| Source::File { file_id }).collect(),
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn file_row(
    app: &SppyApp,
    ui: &mut egui::Ui,
    file_id: &sppy_proto::FileId,
    name: &str,
    folder: Option<&str>,
    size: u64,
    subs: bool,
    can_add: bool,
) {
    let id = ui.scope_id().with(("library-file", file_id));
    theme::row(ui, id, false, |ui, hovered| {
        let add = can_add
            && ui
                .add(
                    egui::Button::new(egui::RichText::new("+").strong().color(if hovered {
                        theme::ACCENT
                    } else {
                        theme::MUTED
                    }))
                    .frame(false),
                )
                .on_hover_text("Add to the playlist")
                .clicked();
        let r = ui.add(egui::Label::new(name).truncate().sense(egui::Sense::click()));
        let r = match folder {
            Some(f) => r.on_hover_text(f),
            None => r,
        };
        if add || (can_add && r.double_clicked()) {
            add_files(app, vec![file_id.clone()]);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(egui::RichText::new(human_size(size)).small().color(theme::MUTED));
            if subs {
                theme::pill(ui, "subs", theme::MUTED);
            }
        });
    });
}

/// A line of the tree: a file, or a folder with what is in it below if it is open.
struct Line<'a> {
    node: &'a LibraryNode,
    depth: usize,
    /// Of a folder: what egui knows by it whether the folder is open.
    id: egui::Id,
}

fn folder_state(ctx: &egui::Context, line: &Line) -> CollapsingState {
    CollapsingState::load_with_default_open(ctx, line.id, line.depth == 0)
}

/// The lines of the tree there are with the folders open that are.
fn lines<'a>(
    ctx: &egui::Context,
    nodes: &'a [LibraryNode],
    depth: usize,
    parent: egui::Id,
    out: &mut Vec<Line<'a>>,
) {
    for node in nodes {
        let LibraryNode::Dir { name, children } = node else {
            out.push(Line { node, depth, id: parent });
            continue;
        };
        let id = parent.with(name);
        let line = Line { node, depth, id };
        let open = folder_state(ctx, &line).is_open();
        out.push(line);
        if open {
            lines(ctx, children, depth + 1, id, out);
        }
    }
}

fn folder_row(app: &SppyApp, ui: &mut egui::Ui, line: &Line, name: &str, can_add: bool) {
    ui.horizontal(|ui| {
        let mut state = folder_state(ui.ctx(), line);
        let gap = std::mem::take(&mut ui.spacing_mut().item_spacing.x);
        let icon = egui::collapsing_header::paint_default_icon;
        if state.show_toggle_button(ui, icon).clicked() {
            state.store(ui.ctx());
        }
        ui.spacing_mut().item_spacing.x = gap;
        ui.label(egui::RichText::new(name).strong());
        let add = egui::RichText::new("+ add all").small().color(theme::ACCENT);
        if can_add
            && ui
                .add(egui::Button::new(add).frame(false))
                .on_hover_text("Add every file in this folder")
                .clicked()
        {
            add_files(app, files_under(line.node));
        }
    });
}

fn tree(app: &SppyApp, ui: &mut egui::Ui, roots: &[LibraryNode], can_add: bool) {
    let mut shown = Vec::new();
    lines(ui.ctx(), roots, 0, ui.scope_id().with("library"), &mut shown);
    let (file, folder) = (theme::row_height(ui), ui.spacing().interact_size.y);
    let height = |i: usize| match shown[i].node {
        LibraryNode::Dir { .. } => folder,
        LibraryNode::File { .. } => file,
    };
    theme::rows(ui, shown.len(), height, None, |ui, i| {
        let line = &shown[i];
        let mut place = ui.max_rect();
        place.min.x += line.depth as f32 * ui.spacing().indent;
        let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(place));
        match line.node {
            LibraryNode::Dir { name, .. } => folder_row(app, ui, line, name, can_add),
            LibraryNode::File { file_id, name, size, subtitles, .. } => {
                file_row(app, ui, file_id, name, None, *size, !subtitles.is_empty(), can_add);
            }
        }
    });
}

pub fn show(app: &mut SppyApp, ui: &mut egui::Ui, snap: &Snapshot) {
    let can_add = snap.can_control() && snap.connected();
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut app.ui.room.library_query)
                .hint_text("Search")
                .margin(egui::Margin::symmetric(8, 5))
                .desired_width(280.0),
        );
        if !app.ui.room.library_query.is_empty() && ui.button("✕").clicked() {
            app.ui.room.library_query.clear();
        }
        if snap.is_host && ui.add_enabled(snap.connected(), egui::Button::new("Rescan")).clicked() {
            app.send(UiCommand::RescanLibrary);
            // The library folders are also where this computer finds its local copies.
            app.apply_media_folders(true);
        }
    });
    let Some(roots) = &snap.library else {
        ui.weak(match snap.library_problem {
            None => "Loading…",
            Some(LibraryProblem::Late) => {
                "The list of files does not come from the server. Still trying…"
            }
            Some(LibraryProblem::TooLarge) if snap.is_host => {
                "The shared folders hold too many files to show. Share fewer folders."
            }
            Some(LibraryProblem::TooLarge) => {
                "The host shares too many files to show. Ask them to share fewer folders."
            }
            Some(LibraryProblem::Unreadable) => "The server's list of files cannot be read.",
        });
        return;
    };
    if roots.is_empty() {
        if snap.is_host && app.host().is_some() {
            ui.weak("Nothing shared yet: add a folder in Settings → My media folders, then Save.");
        } else if snap.is_host {
            ui.weak("Nothing shared yet: add a folder in Settings → Server folders.");
        } else {
            ui.weak("The host has not shared any media folders.");
        }
        return;
    }
    if app.ui.room.library_query.trim().is_empty() {
        app.ui.room.library_search = Default::default();
        tree(app, ui, roots, can_add);
        return;
    }
    let hits = app.ui.room.library_search.hits(roots, &app.ui.room.library_query);
    if hits.is_empty() {
        ui.weak("Nothing found.");
    }
    if can_add && hits.len() > 1 && ui.button(format!("+ all {} results", hits.len())).clicked() {
        add_files(app, hits.iter().map(|h| h.file_id.clone()).collect());
    }
    let height = theme::row_height(ui);
    theme::rows(
        ui,
        hits.len(),
        |_| height,
        None,
        |ui, i| {
            let h = &hits[i];
            file_row(app, ui, &h.file_id, &h.name, Some(&h.folder), h.size, false, can_add);
        },
    );
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use egui::accesskit::Role;
    use egui_kittest::kittest::Queryable;
    use sppy_proto::{ControlMode, FileId, RoomState};

    use super::*;
    use crate::app::Tab;
    use crate::testing::{self, TestApp};

    fn file(id: &str, name: &str) -> LibraryNode {
        LibraryNode::File {
            file_id: FileId(id.into()),
            name: name.into(),
            size: 1 << 30,
            fingerprint: None,
            subtitles: vec![],
        }
    }

    fn dir(name: &str, children: Vec<LibraryNode>) -> LibraryNode {
        LibraryNode::Dir { name: name.into(), children }
    }

    /// The library tab of someone who may add to the playlist.
    fn library(roots: Vec<LibraryNode>) -> TestApp {
        let mut app = testing::app(testing::config());
        app.harness.state_mut().ui.tab = Tab::Library;
        app.show(Snapshot { library: Some(Arc::new(roots)), ..testing::in_room(1, "bob") });
        app.sent();
        app
    }

    /// Not "Loading…" for ever, nor that nothing is shared.
    #[test]
    fn a_list_that_does_not_come_says_why() {
        let mut app = testing::app(testing::config());
        app.harness.state_mut().ui.tab = Tab::Library;
        for (problem, text) in [
            (None, "Loading…"),
            (Some(LibraryProblem::Late), "Still trying"),
            (Some(LibraryProblem::TooLarge), "too many files"),
            (Some(LibraryProblem::Unreadable), "cannot be read"),
        ] {
            app.show(Snapshot { library_problem: problem, ..testing::in_room(1, "bob") });
            assert!(app.harness.query_by_label_contains(text).is_some(), "{text}");
        }
    }

    fn added(ids: &[&str]) -> UiCommand {
        let source = |id: &&str| Source::File { file_id: FileId((*id).into()) };
        UiCommand::PlaylistAdd(ids.iter().map(source).collect())
    }

    /// Thousands of rows took longer to draw than a frame lasts.
    #[test]
    fn only_the_files_in_view_are_drawn() {
        let files = (1..=3_000).map(|i| file(&format!("f{i}"), &format!("Film {i}"))).collect();
        let mut app = library(vec![dir("Films", files)]);
        let drawn = |app: &TestApp| app.harness.query_all_by_label_contains("Film ").count();
        assert!((5..40).contains(&drawn(&app)), "{} rows", drawn(&app));
        let over = app.harness.get_by_label("Film 3").rect().center();
        app.scroll(over, -1e6);
        assert!((5..40).contains(&drawn(&app)), "{} rows", drawn(&app));
        let last = app.harness.get_by_label("Film 3000").rect();
        assert!(last.bottom() < 640.0, "the end is out of reach: {last:?}");
    }

    #[test]
    fn selected_text_stays_selected_while_the_list_scrolls() {
        use egui::text_selection::LabelSelectionState;
        let files = (1..=60).map(|i| file(&format!("f{i}"), &format!("Film {i}"))).collect();
        let mut app = library(vec![dir("Films", files)]);
        let selected =
            |app: &TestApp| app.harness.ctx.plugin::<LabelSelectionState>().lock().has_selection();
        let name = app.harness.get_by_label("Film 6").rect();
        let (from, to) = (name.left_center() + egui::vec2(1.0, 0.0), name.center());
        app.harness.drag_at(from);
        app.harness.step();
        app.harness.hover_at(to);
        app.harness.step();
        app.harness.drop_at(to);
        app.harness.run();
        assert!(selected(&app), "nothing is selected to begin with");
        app.scroll(to, -150.0);
        assert!(app.harness.get_by_label("Film 6").rect().top() < name.top(), "it scrolled");
        assert!(selected(&app));
    }

    /// The rows have places of a height set beforehand: what is in them has to fit.
    #[test]
    fn a_row_is_as_high_as_said() {
        let ui = |ui: &mut egui::Ui, heights: &mut Vec<(f32, f32)>| {
            theme::apply(ui.ctx());
            let r = ui.scope(|ui| {
                theme::row(ui, egui::Id::unique("row"), false, |ui, _| {
                    ui.label("Film");
                    theme::pill(ui, "subs", theme::MUTED);
                    theme::icon(ui, "✕", "Remove");
                })
            });
            heights.push((r.response.rect.height(), theme::row_height(ui)));
        };
        let mut h =
            egui_kittest::Harness::builder().allow_missing_glyphs().build_ui_state(ui, Vec::new());
        h.run();
        let (drawn, said) = *h.state().last().unwrap();
        assert_eq!(drawn, said);
    }

    #[test]
    fn folders_open_and_close_and_are_added_whole() {
        let inner = dir("Season 1", vec![file("a", "Episode 1"), file("b", "Episode 2")]);
        let mut app = library(vec![dir("Series", vec![inner, file("c", "Pilot")])]);
        let find = |app: &TestApp, label| app.harness.query_by_label(label).map(|n| n.rect());
        assert!(find(&app, "Episode 1").is_none(), "only the shared folder itself is open");
        let (series, season) = (find(&app, "Series").unwrap(), find(&app, "Season 1").unwrap());
        assert!(series.left() < season.left() && series.bottom() <= season.top());
        // The arrow stands before the name.
        let arrow = |r: egui::Rect| r.left_center() - egui::vec2(8.0, 0.0);
        let click = |app: &mut TestApp, at| {
            app.harness.hover_at(at);
            app.harness.drag_at(at);
            app.harness.drop_at(at);
            app.harness.run();
        };
        click(&mut app, arrow(season));
        let episode = find(&app, "Episode 1").expect("the folder is open");
        assert!(episode.left() > season.left() && episode.top() >= season.bottom());
        assert!(find(&app, "Pilot").unwrap().top() > find(&app, "Episode 2").unwrap().bottom());
        let all = app.harness.get_all_by_role_and_label(Role::Button, "+ add all").nth(1);
        all.expect("one for each folder").click();
        app.harness.run();
        assert_eq!(app.sent(), [added(&["a", "b"])]);
        click(&mut app, arrow(series));
        assert!(find(&app, "Season 1").is_none() && find(&app, "Pilot").is_none());
    }

    /// What was found is kept, but not longer than it holds.
    #[test]
    fn a_search_follows_the_words_and_the_library() {
        let mut app = library(vec![dir("Films", vec![file("a", "Alien"), file("b", "Brazil")])]);
        let shown = |app: &mut TestApp, query: &str| {
            app.harness.state_mut().ui.room.library_query = query.into();
            app.harness.run();
            ["Alien", "Aliens", "Brazil"].map(|name| app.harness.query_by_label(name).is_some())
        };
        assert_eq!(shown(&mut app, "alien"), [true, false, false]);
        assert_eq!(shown(&mut app, "bra"), [false, false, true]);
        assert_eq!(shown(&mut app, "alien"), [true, false, false]);
        let more = vec![dir("Films", vec![file("a", "Alien"), file("c", "Aliens")])];
        app.show(Snapshot { library: Some(Arc::new(more)), ..testing::in_room(1, "bob") });
        assert_eq!(shown(&mut app, "alien"), [true, true, false]);
        app.harness.get_by_role_and_label(Role::Button, "+ all 2 results").click();
        app.harness.run();
        assert_eq!(app.sent(), [added(&["a", "c"])]);
    }

    #[test]
    fn nothing_is_added_without_the_right_to() {
        let mut app = library(vec![]);
        let mut snap = testing::in_room(1, "bob");
        let room = snap.room.take().unwrap();
        let mut room = RoomState { control_mode: ControlMode::HostOnly, ..room };
        room.participants[0].is_host = false;
        let roots = Arc::new(vec![dir("Films", vec![file("a", "Alien")])]);
        app.show(Snapshot { room: Some(room), library: Some(roots), ..snap });
        app.harness.get_by_label("Alien");
        assert!(app.harness.query_by_label("+ add all").is_none());
    }
}

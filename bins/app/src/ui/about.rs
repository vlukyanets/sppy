//! What sppy is and what it is made of: its version and license, and the licenses of the
//! libraries built into it, which every copy has to carry (they are inside the program).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use sppy_client_core::update::CURRENT;
use sppy_licenses::{APP, Library};

use super::theme;

const REPOSITORY: &str = "https://github.com/vlukyanets/sppy";

/// The licenses window while it is open: what the list shows and which library.
#[derive(Debug, Default)]
pub struct LicensesView {
    filter: String,
    /// An index into `APP.libraries()`.
    selected: usize,
}

/// The open licenses window. It draws itself on its own (a deferred viewport), so what it
/// shows is shared with it; drawn together with the main window, it repainted at every
/// change of the room and made the main window repaint at every move of the mouse.
#[derive(Default)]
pub struct LicensesWindow {
    view: Arc<Mutex<LicensesView>>,
    closed: Arc<AtomicBool>,
}

/// The About card of Settings; its button opens the licenses window.
pub fn card(ui: &mut egui::Ui, licenses: &mut Option<LicensesWindow>) {
    theme::card(ui, "About", None, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("sppy {CURRENT}, free software under the MIT or Apache 2.0 license."));
            ui.hyperlink_to("Source code", REPOSITORY);
        });
        if ui.button("Third-party licenses").clicked() && licenses.is_none() {
            *licenses = Some(LicensesWindow::default());
        }
    });
}

/// A window of its own (an ordinary egui window where there are no native ones, as in
/// tests): the libraries on the left, the license files of the chosen one on the right.
pub fn licenses_window(app: &mut crate::app::SppyApp, ctx: &egui::Context) {
    let Some(window) = &app.ui.licenses else { return };
    if window.closed.load(Ordering::Relaxed) {
        app.ui.licenses = None;
        return;
    }
    let (view, closed) = (window.view.clone(), window.closed.clone());
    let builder = egui::ViewportBuilder::default()
        .with_title("sppy: third-party licenses")
        .with_inner_size([860.0, 600.0])
        .with_min_inner_size([520.0, 320.0]);
    let id = egui::ViewportId::from_hash_of("third-party licenses");
    ctx.show_viewport_deferred(id, builder, move |ui, class| {
        let embedded = class == egui::ViewportClass::EmbeddedWindow;
        let close = embedded && ui.button("Close").clicked();
        contents(ui, &mut view.lock().expect("licenses view"));
        if close || ui.input(|i| i.viewport().close_requested()) {
            closed.store(true, Ordering::Relaxed);
            // The main window stops showing it.
            ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
        }
    });
}

fn contents(ui: &mut egui::Ui, view: &mut LicensesView) {
    let libraries = APP.libraries();
    let side = theme::panel_frame(ui, egui::Margin::symmetric(10, 8));
    egui::Panel::left("licenses list")
        .frame(side)
        .resizable(true)
        .default_size(260.0)
        .min_size(180.0)
        .show(ui, |ui| {
            let label = ui.label("Filter");
            ui.add(
                egui::TextEdit::singleline(&mut view.filter)
                    .hint_text("library name")
                    .desired_width(f32::INFINITY),
            )
            .labelled_by(label.id);
            let shown = matching(libraries, &view.filter);
            theme::muted(ui, &format!("{} of {} libraries", shown.len(), libraries.len()));
            ui.add_space(4.0);
            let row = ui.spacing().interact_size.y;
            egui::ScrollArea::vertical().auto_shrink(false).show_rows(
                ui,
                row,
                shown.len(),
                |ui, rows| {
                    for &index in &shown[rows] {
                        let library = &libraries[index];
                        let text = format!("{} {}", library.name, library.version);
                        let button = egui::Button::selectable(view.selected == index, text)
                            .min_size(egui::vec2(ui.available_width(), row));
                        if ui.add(button).clicked() {
                            view.selected = index;
                        }
                    }
                },
            );
        });
    egui::CentralPanel::default().show(ui, |ui| {
        let Some(library) = libraries.get(view.selected) else { return };
        ui.heading(format!("{} {}", library.name, library.version));
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("License: {}", library.license));
            if let Some(repository) = library.repository {
                ui.hyperlink_to("Source code", repository);
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().auto_shrink(false).id_salt(library.name).show(ui, |ui| {
            for (file, text) in APP.files(library) {
                ui.add_space(6.0);
                ui.strong(file);
                ui.add(egui::Label::new(egui::RichText::new(text).monospace()).wrap());
            }
        });
    });
}

/// The libraries whose name contains `filter` (any case), as indexes.
fn matching(libraries: &[Library], filter: &str) -> Vec<usize> {
    let filter = filter.trim().to_lowercase();
    (0..libraries.len()).filter(|&i| libraries[i].name.to_lowercase().contains(&filter)).collect()
}

#[cfg(test)]
mod tests {
    use egui::accesskit::Role;
    use egui_kittest::kittest::Queryable;

    use crate::testing;

    fn open_licenses() -> testing::TestApp {
        let mut app = testing::app(testing::config());
        app.harness.state_mut().ui.settings_open = true;
        app.harness.run();
        app.harness.get_by_label("Third-party licenses").scroll_to_me();
        app.harness.run();
        app.harness.get_by_label("Third-party licenses").click();
        app.harness.run();
        app
    }

    #[test]
    fn a_library_is_found_by_name_and_shows_its_license() {
        let mut app = open_licenses();
        let total = sppy_licenses::APP.libraries().len();
        assert!(app.harness.query_by_label(&format!("{total} of {total} libraries")).is_some());

        let filter = app.harness.get_by_role_and_label(Role::TextInput, "Filter");
        filter.focus();
        filter.type_text("TOKIO-RUSTLS");
        app.harness.run();
        assert!(app.harness.query_by_label(&format!("1 of {total} libraries")).is_some());
        let tokio_rustls = sppy_licenses::APP
            .libraries()
            .iter()
            .find(|l| l.name == "tokio-rustls")
            .expect("sppy is built with tokio-rustls");
        let name = format!("{} {}", tokio_rustls.name, tokio_rustls.version);
        app.harness.get_by_role_and_label(Role::Button, &name).click();
        app.harness.run();

        // Its button in the list and the heading over its licenses.
        assert_eq!(app.harness.query_all_by_label(&name).count(), 2);
        assert!(app.harness.query_by_label_contains(tokio_rustls.license).is_some());
        assert!(app.harness.query_by_label_contains("Permission is hereby granted").is_some());
        assert!(app.harness.query_by_label_contains("TERMS AND CONDITIONS FOR USE").is_some());
    }

    #[test]
    fn the_licenses_window_closes() {
        let mut app = open_licenses();
        assert!(app.harness.state().ui.licenses.is_some());
        app.harness.get_by_role_and_label(Role::Button, "Close").click();
        app.harness.run();
        assert!(app.harness.state().ui.licenses.is_none());
        assert!(app.harness.query_by_role_and_label(Role::TextInput, "Filter").is_none());
    }
}

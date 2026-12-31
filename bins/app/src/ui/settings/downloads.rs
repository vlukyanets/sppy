//! The Downloads card.

use sppy_client_core::api::UiCommand;

use super::Edited;
use super::fields::{form, number_field};
use crate::ui::{numbers, theme};

/// More than any disk holds; far less than client.toml can.
const MAX_CACHE_GB: u64 = 1_000_000;

/// `in_use`: how many bytes the cache holds.
pub(super) fn card(ui: &mut egui::Ui, edited: &mut Edited, in_use: u64, send: &dyn Fn(UiCommand)) {
    let c = &mut edited.config;
    theme::card(ui, "Downloads", None, |ui| {
        ui.checkbox(&mut c.prefetch_next, "Download the next playlist item in advance");
        form(ui, "downloads", |ui| {
            number_field(
                ui,
                "Cache limit",
                &mut edited.numbers,
                &mut c.cache_limit_gb,
                |v| v.to_string(),
                |t| numbers::whole(t, "GB", 1, Some(MAX_CACHE_GB)),
                "GB",
            );
            ui.end_row();
            ui.label("In use");
            ui.horizontal(|ui| {
                ui.label(format!("{:.1} GB", in_use as f64 / (1u64 << 30) as f64));
                if ui.button("Clear cache").clicked() {
                    send(UiCommand::ClearCache);
                }
            });
            ui.end_row();
        });
    });
}

#[cfg(test)]
mod tests {
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};

    #[test]
    fn a_cache_limit_past_any_disk_is_refused() {
        let mut app = crate::testing::app(crate::testing::config());
        app.harness.state_mut().ui.settings_open = true;
        app.harness.run();
        app.harness.get_by_role_and_label(Role::TextInput, "Cache limit").scroll_to_me();
        app.harness.run();
        let field = app.harness.get_by_role_and_label(Role::TextInput, "Cache limit");
        field.focus();
        field.type_text("99999999999999999");
        app.harness.run();
        app.harness.get_by_label("From 1 to 1000000");
        let save = app.harness.get_by_role_and_label(Role::Button, "Save");
        assert!(save.accesskit_node().is_disabled());
    }
}

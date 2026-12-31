//! The card about who opens invite links.

use crate::app::UiState;
use crate::ui::{RED, theme};

/// Nothing where that cannot be told.
pub(super) fn card(ui: &mut egui::Ui, state: &mut UiState) {
    if let Some(Some(registered)) = state.link_handler {
        theme::card(ui, "Invite links", None, |ui| {
            let (text, button) = if registered {
                (
                    "Clicking an sppys:// link opens this app with the link filled in.",
                    "Unregister this app for sppys:// links",
                )
            } else {
                (
                    "Clicking an sppys:// link in a browser or messenger can open this \
                             app with the link filled in.",
                    "Register this app for sppys:// links",
                )
            };
            theme::muted(ui, text);
            if ui.button(button).clicked() {
                let result =
                    if registered { crate::links::unregister() } else { crate::links::register() };
                state.link_handler_error = result.err();
                state.link_handler = None;
            }
            if let Some(e) = &state.link_handler_error {
                ui.colored_label(RED, e);
            }
        });
    }
}

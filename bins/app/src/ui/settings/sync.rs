//! The Sync card.

use sppy_client_core::config::{MsField, SyncParams};

use super::Edited;
use super::fields::{Drafts, form, number_field};
use crate::ui::{YELLOW, numbers, theme};

/// `problems`: what was wrong in client.toml.
pub(super) fn card(ui: &mut egui::Ui, edited: &mut Edited, problems: &[String]) {
    let c = &mut edited.config;
    theme::card(ui, "Sync", None, |ui| {
        for p in problems {
            ui.colored_label(YELLOW, p);
        }
        form(ui, "offset", |ui| {
            offset_field(ui, &mut edited.numbers, &mut c.player.offset_ms);
            ui.end_row();
        });
        theme::muted(
            ui,
            "My player runs this far ahead of the room (behind if negative): e.g. \
                     -5000 for a copy whose intro is 5 s shorter, or a few hundred for a \
                     screen that shows everything late. Nobody else is shifted.",
        );
        ui.add_space(4.0);
        form(ui, "sync", |ui| {
            dead_band_field(ui, &mut edited.numbers, &mut c.advanced);
            ui.end_row();
        });
        theme::muted(
            ui,
            "Drifts below the dead band are left alone. With Bluetooth headphones \
                     300-400 ms keeps the player from speeding up after every start.",
        );
    });
}

fn ms_field(
    ui: &mut egui::Ui,
    label: &'static str,
    drafts: &mut Drafts,
    value: &mut u64,
    (min, max): (u64, Option<u64>),
) {
    number_field(
        ui,
        label,
        drafts,
        value,
        |v| v.to_string(),
        |t| numbers::whole(t, "ms", min, max),
        "ms",
    );
}

/// My player's offset from the room, signed.
fn offset_field(ui: &mut egui::Ui, drafts: &mut Drafts, value: &mut i64) {
    let max = sppy_client_core::config::MAX_OFFSET_MS;
    number_field(
        ui,
        "My offset",
        drafts,
        value,
        |v| v.to_string(),
        |t| numbers::signed(t, "ms", max),
        "ms",
    );
}

/// The one sync threshold in the window: the drift left alone (Bluetooth headphones want
/// more, see the README). The others are only in client.toml; the range named here keeps
/// the dead band above the speed correction exit.
fn dead_band_field(ui: &mut egui::Ui, drafts: &mut Drafts, p: &mut SyncParams) {
    let (lowest, highest) = MsField::DeadBand.limits();
    let min = lowest.max(p.speed_exit_ms + 1);
    ms_field(ui, MsField::DeadBand.label(), drafts, &mut p.dead_band_ms, (min, highest));
}

#[cfg(test)]
mod tests {
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::super::save_blocker;
    use super::*;
    use crate::ui::numbers::Draft;

    struct Sync {
        drafts: Drafts,
        params: SyncParams,
    }

    fn sync() -> Harness<'static, Sync> {
        let state = Sync { drafts: Drafts::new(), params: SyncParams::default() };
        let mut h = Harness::builder().with_size([520.0, 480.0]).build_ui_state(
            |ui, s: &mut Sync| {
                theme::apply(ui.ctx());
                form(ui, "sync", |ui| dead_band_field(ui, &mut s.drafts, &mut s.params));
            },
            state,
        );
        h.run();
        h
    }

    fn field<'h>(h: &'h Harness<'static, Sync>, label: &'h str) -> egui_kittest::Node<'h> {
        h.get_by_role_and_label(Role::TextInput, label)
    }

    /// The threshold it must stay above is not shown, so the field names the range.
    #[test]
    fn the_dead_band_stays_in_its_range() {
        let mut h = sync();
        let dead_band = field(&h, "Dead band");
        assert_eq!(dead_band.value().as_deref(), Some("100"));
        dead_band.focus();
        dead_band.type_text("00");
        h.run();
        h.get_by_label("From 31 to 5000");
        assert_eq!(h.state().params.dead_band_ms, 100);
        assert_eq!(
            save_blocker(&h.state().drafts, &h.state().params, "", "").as_deref(),
            Some("Fix the values in red to save.")
        );
        h.state_mut().drafts.get_mut("Dead band").expect("typed into").text.clear();
        h.run();
        field(&h, "Dead band").type_text("2000");
        h.run();
        assert_eq!(h.state().params.dead_band_ms, 2000, "past the seek and jump thresholds");
        assert!(h.query_by_label("From 31 to 5000").is_none());
        assert_eq!(save_blocker(&h.state().drafts, &h.state().params, "", ""), None);
    }

    fn offset() -> Harness<'static, (Drafts, i64)> {
        let mut h = Harness::builder().with_size([520.0, 200.0]).build_ui_state(
            |ui, s: &mut (Drafts, i64)| {
                theme::apply(ui.ctx());
                form(ui, "offset", |ui| offset_field(ui, &mut s.0, &mut s.1));
            },
            // The field emptied, as if the "0" in it had been deleted.
            (Drafts::from([("My offset", Draft { text: String::new(), error: None })]), 0),
        );
        h.run();
        h
    }

    #[test]
    fn the_offset_takes_a_sign_and_names_its_limits() {
        let mut h = offset();
        let field = h.get_by_role_and_label(Role::TextInput, "My offset");
        field.focus();
        field.type_text("-250");
        h.run();
        assert_eq!(h.state().1, -250, "behind the room");
        let field = h.get_by_role_and_label(Role::TextInput, "My offset");
        field.type_text("0000");
        h.run();
        h.get_by_label("From -600000 to 600000");
        assert_eq!(h.state().1, -250, "keeps the last valid value");
        assert!(save_blocker(&h.state().0, &SyncParams::default(), "", "").is_some());
    }
}

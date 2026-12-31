//! What the cards of Settings are made of.

use std::collections::HashMap;

use crate::ui::RED;
use crate::ui::numbers::Draft;

/// What is typed into the fields for numbers, by their labels.
pub(super) type Drafts = HashMap<&'static str, Draft>;

/// A path that may be long: cut with "…" to the room left (full path on hover), so it
/// does not widen the window and push the hints out of sight.
pub(super) fn path_label(ui: &mut egui::Ui, path: &str) {
    ui.add(egui::Label::new(path).truncate()).on_hover_text(path);
}

/// Two columns: labels on the left, all of the same width.
pub(super) fn form(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id).num_columns(2).min_col_width(150.0).spacing([12.0, 8.0]).show(ui, add);
}

pub(super) fn wide_edit(ui: &mut egui::Ui, text: &mut String, hint: &str) -> egui::Response {
    ui.add(
        egui::TextEdit::singleline(text)
            .hint_text(hint)
            .margin(egui::Margin::symmetric(8, 4))
            .desired_width(360.0),
    )
}

/// A form row with a plain text field for a number, named by its label (also for screen
/// readers; the label keys its draft). The setting changes only while the text is valid;
/// otherwise the reason is shown next to the field.
pub(super) fn number_field<T: Copy>(
    ui: &mut egui::Ui,
    label: &'static str,
    drafts: &mut Drafts,
    value: &mut T,
    show: impl Fn(T) -> String,
    parse: impl Fn(&str) -> Result<T, String>,
    unit: &str,
) {
    let label_id = ui.label(label).id;
    let draft = drafts.entry(label).or_insert_with(|| Draft { text: show(*value), error: None });
    ui.horizontal(|ui| {
        let mut edit = egui::TextEdit::singleline(&mut draft.text)
            .margin(egui::Margin::symmetric(8, 4))
            .desired_width(80.0);
        if draft.error.is_some() {
            edit = edit.text_color(RED);
        }
        if ui.add(edit).labelled_by(label_id).changed() {
            match parse(&draft.text) {
                Ok(v) => {
                    *value = v;
                    draft.error = None;
                }
                Err(e) => draft.error = Some(e),
            }
        }
        if !unit.is_empty() {
            ui.label(unit);
        }
        if let Some(e) = &draft.error {
            ui.colored_label(RED, e);
        }
    });
}

//! The Hosting card.

use sppy_client_core::netaddr::{self, LocalIp};

use super::Edited;
use super::fields::{form, number_field, wide_edit};
use crate::ui::{numbers, theme};

pub(super) fn card(ui: &mut egui::Ui, edited: &mut Edited, local_ips: &[LocalIp]) {
    let c = &mut edited.config;
    theme::card(ui, "Hosting", Some("Used when you click Become host."), |ui| {
        form(ui, "host", |ui| {
            let h = &mut c.host;
            ui.label("Listen on");
            let options = netaddr::listen_options(local_ips, h.listen.ip());
            let mut ip = h.listen.ip();
            let current = options.iter().find(|(o, _)| *o == ip).map(|(_, l)| l.clone());
            egui::ComboBox::from_id_salt("listen-ip")
                .selected_text(current.unwrap_or_default())
                .width(260.0)
                .show_ui(ui, |ui| {
                    for (o, label) in &options {
                        ui.selectable_value(&mut ip, *o, label);
                    }
                })
                .response
                .on_hover_text("Where the server accepts connections; all addresses by default");
            h.listen.set_ip(ip);
            ui.end_row();
            let mut port = h.listen.port();
            number_field(
                ui,
                "Port",
                &mut edited.numbers,
                &mut port,
                |v| v.to_string(),
                |t| numbers::whole(t, "", 1, Some(65_535)).map(|p| p as u16),
                "",
            );
            h.listen.set_port(port);
            ui.end_row();
            ui.label("Public address");
            let mut public = h.public_address.clone().unwrap_or_default();
            if wide_edit(ui, &mut public, "e.g. mybox.tailnet.ts.net").changed() {
                h.public_address = Some(public.trim().to_owned()).filter(|s| !s.is_empty());
            }
            ui.end_row();
        });
    });
}

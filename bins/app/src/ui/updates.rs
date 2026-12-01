//! "Is there a newer sppy?": the banner when there is, and the Updates card in Settings.

use sppy_client_core::update::{CURRENT, UpdateCheck};

use super::theme;
use crate::app::SppyApp;

/// "sppy 0.4.1 is available", until dismissed.
pub fn banner(app: &mut SppyApp, ui: &mut egui::Ui) {
    let Some(UpdateCheck::Newer(release)) = &app.ui.update else { return };
    if app.ui.update_dismissed {
        return;
    }
    let (version, url) = (release.version.clone(), release.url.clone());
    theme::callout(ui, theme::ACCENT, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("sppy {version} is available (you have {CURRENT})."));
            ui.hyperlink_to("Download", url);
            if ui.button("Dismiss").clicked() {
                app.ui.update_dismissed = true;
            }
        });
    });
}

/// The Updates card of Settings; whether "Check now" was clicked.
pub fn card(
    ui: &mut egui::Ui,
    check_updates: &mut bool,
    checking: bool,
    last: Option<&UpdateCheck>,
) -> bool {
    let about = "Asks GitHub for the newest version; only this app's version is sent.";
    let mut check_now = false;
    theme::card(ui, "Updates", Some(about), |ui| {
        ui.checkbox(check_updates, "Check for updates when sppy starts");
        ui.horizontal_wrapped(|ui| {
            check_now = ui.add_enabled(!checking, egui::Button::new("Check now")).clicked();
            match (checking, last) {
                (true, _) => theme::muted(ui, "Checking…"),
                (false, Some(UpdateCheck::Newer(r))) => {
                    ui.label(format!("sppy {} is available.", r.version));
                    ui.hyperlink_to("Download", &r.url);
                }
                (false, Some(UpdateCheck::UpToDate)) => {
                    theme::muted(ui, &format!("You have the latest version ({CURRENT})."))
                }
                (false, Some(UpdateCheck::Failed(e))) => {
                    ui.colored_label(super::RED, format!("Could not check: {e}"));
                }
                (false, None) => {}
            }
        });
    });
    check_now
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use egui_kittest::kittest::Queryable;

    use crate::testing;

    const NEWER: &str = r#"{"tag_name":"v99.0.0","html_url":"https://example.org/r"}"#;
    const SAME: &str =
        concat!(r#"{"tag_name":"v"#, env!("CARGO_PKG_VERSION"), r#"","html_url":"u"}"#);

    #[test]
    fn with_the_setting_on_a_newer_version_is_announced_at_start() {
        let (url, hits) = testing::http_answering(NEWER);
        let mut config = testing::config();
        config.check_updates = true;
        let mut app = testing::app_asking(config, url);
        app.wait_for_label("sppy 99.0.0 is available");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        app.harness.get_by_label("Dismiss").click();
        app.harness.run();
        assert!(app.harness.query_by_label_contains("is available").is_none());
    }

    /// Off by default: nothing is asked of GitHub unless the person wants it.
    #[test]
    fn by_default_nothing_is_asked() {
        let (url, hits) = testing::http_answering(NEWER);
        let mut app = testing::app_asking(testing::config(), url);
        for _ in 0..20 {
            app.harness.step();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn check_now_in_settings() {
        let (url, hits) = testing::http_answering(SAME);
        let mut app = testing::app_asking(testing::config(), url);
        app.harness.state_mut().ui.settings_open = true;
        app.harness.run();
        // Settings scroll: bring the button into view, as a person would.
        app.harness.get_by_label("Check now").scroll_to_me();
        app.harness.run();
        app.harness.get_by_label("Check now").click();
        app.wait_for_label("You have the latest version");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }
}

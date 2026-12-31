//! "Is there a newer sppy?": the banner when there is, the Updates card in Settings and
//! installing it. Only an install made by the Windows installer has any of them.

use sppy_client_core::api::ConnState;
use sppy_client_core::update::{CURRENT, RELEASES_URL, Release, UpdateCheck};

use super::theme;
use crate::app::SppyApp;
use crate::updates::{Install, Updates};

/// "sppy 0.4.1 is available", until dismissed.
pub fn banner(app: &mut SppyApp, ui: &mut egui::Ui) {
    // Refused by a newer server, the offer stands under the refusal instead.
    if app.updates.updater.is_none() || app.updates.dismissed || refused_as_older(app).is_some() {
        return;
    }
    let Some(UpdateCheck::Newer(release)) = &app.updates.found else { return };
    let release = release.clone();
    let mut install = false;
    theme::callout(ui, theme::ACCENT, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("sppy {} is available (you have {CURRENT}).", release.version));
            install = install_controls(ui, &release, app.updates.install());
            if !app.updates.install().busy() && ui.button("Dismiss").clicked() {
                app.updates.dismissed = true;
            }
        });
    });
    if install {
        install_found(app, ui.ctx());
    }
}

/// The protocol of the server that refused this app as too old for it.
fn refused_as_older(app: &SppyApp) -> Option<u32> {
    match app.handle.state.borrow().connection {
        ConnState::Rejected(sppy_proto::ErrorCode::VersionMismatch { server_protocol })
            if server_protocol > sppy_proto::PROTOCOL_VERSION =>
        {
            Some(server_protocol)
        }
        _ => None,
    }
}

/// Under "This server runs a newer sppy": how to get it. An install that updates itself
/// checks when asked (nothing is sent to GitHub before) and installs from here; any other
/// links to the release, to be updated the way it was installed.
pub fn refused_as_older_offer(app: &mut SppyApp, ui: &mut egui::Ui) {
    if refused_as_older(app).is_none() {
        return;
    }
    if app.updates.updater.is_none() {
        ui.hyperlink_to("Get the latest sppy", RELEASES_URL);
        return;
    }
    let (mut check, mut install) = (false, false);
    ui.horizontal_wrapped(|ui| match (app.updates.checking(), &app.updates.found) {
        (true, _) => theme::muted(ui, "Checking for updates…"),
        (false, Some(UpdateCheck::Newer(release))) => {
            ui.label(format!("sppy {} is available.", release.version));
            install = install_controls(ui, release, app.updates.install());
        }
        (false, Some(UpdateCheck::UpToDate)) => theme::muted(
            ui,
            &format!(
                "You have the latest release ({CURRENT}): the server runs a newer build. Ask \
                 the host which one."
            ),
        ),
        (false, Some(UpdateCheck::Failed(e))) => {
            ui.colored_label(super::RED, format!("Could not check: {e}"));
            check = ui.button("Try again").clicked();
            ui.hyperlink_to("Download", RELEASES_URL);
        }
        (false, None) => check = ui.add(theme::primary("Check for updates")).clicked(),
    });
    if check {
        app.updates.check(app.rt.handle(), ui.ctx());
    }
    if install {
        install_found(app, ui.ctx());
    }
}

/// Whoever is in a room is asked first.
pub fn install_found(app: &mut SppyApp, ctx: &egui::Context) {
    let in_a_room = app.in_a_room();
    app.updates.install_found(app.rt.handle(), ctx, in_a_room);
}

/// What the Updates card asks for.
#[derive(Default)]
pub struct CardAction {
    pub check_now: bool,
    pub install: bool,
}

/// The Updates card of Settings.
pub fn card(ui: &mut egui::Ui, check_updates: &mut bool, updates: &Updates) -> CardAction {
    let about = "Asks GitHub for the newest version; only this app's version is sent.";
    let checking = updates.checking();
    let mut action = CardAction::default();
    theme::card(ui, "Updates", Some(about), |ui| {
        ui.checkbox(check_updates, "Check for updates when sppy starts");
        ui.horizontal_wrapped(|ui| {
            action.check_now = ui.add_enabled(!checking, egui::Button::new("Check now")).clicked();
            match (checking, &updates.found) {
                (true, _) => theme::muted(ui, "Checking…"),
                (false, Some(UpdateCheck::Newer(r))) => {
                    ui.label(format!("sppy {} is available.", r.version));
                    action.install = install_controls(ui, r, updates.install());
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
    action
}

/// The button that installs `release`, or how installing it goes; whether it was clicked.
/// A release without an installer (or its checksums) can only be downloaded by hand.
fn install_controls(ui: &mut egui::Ui, release: &Release, state: &Install) -> bool {
    if release.installer.is_none() {
        ui.hyperlink_to("Download", &release.url);
        return false;
    }
    match state {
        Install::No | Install::Asking { failed: None, .. } => {
            ui.add(theme::primary("Install and restart")).clicked()
        }
        Install::Downloading { .. } => {
            theme::muted(ui, "Downloading the update…");
            false
        }
        Install::Closing => {
            theme::muted(ui, "Closing to install the update…");
            false
        }
        Install::Failed(e) | Install::Asking { failed: Some(e), .. } => {
            ui.colored_label(super::RED, format!("Could not update: {e}"));
            let again = ui.button("Try again").clicked();
            ui.hyperlink_to("Download", &release.url);
            again
        }
    }
}

/// Installing closes the app: asked once more while in a room.
pub fn confirm_dialog(app: &mut SppyApp, ctx: &egui::Context) {
    if !matches!(app.updates.install(), Install::Asking { .. }) {
        return;
    }
    let text = if app.host().is_some() {
        "sppy closes to install the update, and the room you host stops for everyone in it. \
         Host again once the new version has started."
    } else {
        "sppy closes to install the update, and you leave the room. Join again once the new \
         version has started."
    };
    let answer = theme::confirm(ctx, "Install the update", "Close and install", true, |ui| {
        ui.label(text);
    });
    if let Some(yes) = answer {
        app.updates.answer(app.rt.handle(), ctx, yes);
    }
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

    /// A release newer than this build whose installer is `msi`, checked by `sums` (made
    /// from the installer's name and contents); the update URL of the server holding them.
    fn release_with_installer(msi: &[u8], sums: impl FnOnce(&str, &[u8]) -> String) -> String {
        release_of("99.0.0", msi, sums)
    }

    fn release_of(version: &str, msi: &[u8], sums: impl FnOnce(&str, &[u8]) -> String) -> String {
        let name = sppy_client_core::update::installer_name(version);
        let sums = sums(&name, msi);
        let msi = msi.to_vec();
        let base = testing::http_files(|base| {
            let latest = format!(
                r#"{{"tag_name":"v{version}","html_url":"{base}/page","assets":[
                    {{"name":"{name}","browser_download_url":"{base}/msi"}},
                    {{"name":"SHA256SUMS","browser_download_url":"{base}/sums"}}]}}"#
            );
            vec![
                ("/latest".into(), latest.into_bytes()),
                ("/msi".into(), msi),
                ("/sums".into(), sums.into_bytes()),
            ]
        });
        format!("{base}/latest")
    }

    fn good_sums(name: &str, msi: &[u8]) -> String {
        format!("{}  {name}\n", sppy_client_core::update::sha256_hex(msi))
    }

    fn checking_config() -> sppy_client_core::config::ClientConfig {
        let mut config = testing::config();
        config.check_updates = true;
        config
    }

    #[test]
    fn install_downloads_the_checked_installer_and_hands_it_over() {
        let url = release_with_installer(b"the new installer", good_sums);
        let mut app = testing::app_asking(checking_config(), url);
        app.wait_for_label("sppy 99.0.0 is available");
        app.harness.get_by_label("Install and restart").click();
        app.wait_for_label("Closing to install the update");
        let launched = app.launched.lock().unwrap().clone();
        assert_eq!(launched.len(), 1);
        assert_eq!(std::fs::read(&launched[0]).unwrap(), b"the new installer");
        assert!(launched[0].ends_with("sppy-v99.0.0-windows-x86_64.msi"), "{launched:?}");
    }

    #[test]
    fn an_installer_that_does_not_match_its_checksum_is_not_run() {
        let url = release_with_installer(b"tampered", |name, _| good_sums(name, b"original"));
        let mut app = testing::app_asking(checking_config(), url);
        app.wait_for_label("sppy 99.0.0 is available");
        app.harness.get_by_label("Install and restart").click();
        app.wait_for_label("does not match SHA256SUMS");
        assert!(app.launched.lock().unwrap().is_empty());
        assert!(app.harness.query_by_label("Try again").is_some());
    }

    #[test]
    fn in_a_room_installing_asks_first() {
        use sppy_client_core::api::{ConnState, Snapshot};
        let url = release_with_installer(b"the new installer", good_sums);
        let mut app = testing::app_asking(checking_config(), url);
        app.wait_for_label("sppy 99.0.0 is available");
        app.ends
            .state
            .send(Snapshot { connection: ConnState::Connected, ..Snapshot::default() })
            .unwrap();
        app.harness.run();
        app.harness.get_by_label("Install and restart").click();
        app.harness.run();
        app.harness.get_by_label("Cancel").click();
        app.harness.run();
        assert!(app.harness.query_by_label_contains("you leave the room").is_none());
        assert!(app.launched.lock().unwrap().is_empty());

        app.harness.get_by_label("Install and restart").click();
        app.harness.run();
        assert!(app.harness.query_by_label_contains("you leave the room").is_some());
        app.harness.get_by_label("Close and install").click();
        app.wait_for_label("Closing to install the update");
        assert_eq!(app.launched.lock().unwrap().len(), 1);
    }

    /// Check for updates again, now at `url`, until the answer is in.
    fn check_again(app: &mut testing::TestApp, url: String) {
        let ctx = app.harness.ctx.clone();
        let state = app.harness.state_mut();
        state.updates.url = url;
        state.updates.check(state.rt.handle(), &ctx);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.harness.state().updates.checking() {
            assert!(std::time::Instant::now() < deadline, "the check goes on");
            app.harness.step();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// What is installed is what the question was about, also when a check fails meanwhile.
    #[test]
    fn a_check_that_fails_meanwhile_does_not_make_the_button_do_nothing() {
        let url = release_with_installer(b"the new installer", good_sums);
        let mut app = testing::app_asking(checking_config(), url);
        app.wait_for_label("sppy 99.0.0 is available");
        app.show(testing::in_room(1, "bob"));
        app.harness.get_by_label("Install and restart").click();
        app.harness.run();
        check_again(&mut app, "http://127.0.0.1:9/gone".into());
        app.harness.get_by_label("Close and install").click();
        app.harness.run();
        app.wait_for_launch();
    }

    /// Not installing after all leaves what went wrong before, and the link to download it
    /// by hand.
    #[test]
    fn a_failed_update_still_says_why_after_cancel() {
        let url = release_with_installer(b"tampered", |name, _| good_sums(name, b"original"));
        let mut app = testing::app_asking(checking_config(), url);
        app.wait_for_label("sppy 99.0.0 is available");
        app.harness.get_by_label("Install and restart").click();
        app.wait_for_label("does not match SHA256SUMS");
        app.show(testing::in_room(1, "bob"));
        app.harness.get_by_label("Try again").click();
        app.harness.run();
        assert!(app.harness.query_by_label_contains("does not match SHA256SUMS").is_some());
        app.harness.get_by_label("Cancel").click();
        app.harness.run();
        assert!(app.harness.query_by_label_contains("you leave the room").is_none());
        assert!(app.harness.query_by_label_contains("does not match SHA256SUMS").is_some());
        assert!(app.harness.query_by_label("Try again").is_some());
        assert!(app.harness.query_by_label("Download").is_some());
    }

    /// An installer downloaded earlier is not run in place of a newer one found since.
    #[test]
    fn a_kept_download_is_not_installed_for_a_newer_release() {
        let url = release_with_installer(b"the new installer", good_sums);
        let mut app = testing::app_asking(checking_config(), url);
        app.wait_for_label("sppy 99.0.0 is available");
        let ctx = app.harness.ctx.clone();
        super::install_found(app.harness.state_mut(), &ctx);
        app.ends.state.send(testing::in_room(1, "bob")).unwrap();
        app.wait_for_label("you leave the room");
        app.harness.get_by_label("Cancel").click();
        app.harness.run();

        check_again(&mut app, release_of("99.0.1", b"a newer one still", good_sums));
        app.wait_for_label("sppy 99.0.1 is available");
        app.harness.get_by_label("Install and restart").click();
        app.harness.run();
        app.harness.get_by_label("Close and install").click();
        app.harness.run();
        app.wait_for_launch();
        let launched = app.launched.lock().unwrap().clone();
        assert_eq!(std::fs::read(&launched[0]).unwrap(), b"a newer one still");
    }

    /// A release without an installer (or without checksums) is only offered as a link.
    #[test]
    fn without_an_installer_the_release_is_only_linked() {
        let (url, _) = testing::http_answering(NEWER);
        let mut app = testing::app_asking(checking_config(), url);
        app.wait_for_label("sppy 99.0.0 is available");
        assert!(app.harness.query_by_label("Download").is_some());
        assert!(app.harness.query_by_label("Install and restart").is_none());
    }

    fn refused_by(app: &testing::TestApp, server_protocol: u32) {
        use sppy_client_core::api::{ConnState, Snapshot};
        let code = sppy_proto::ErrorCode::VersionMismatch { server_protocol };
        let snap = Snapshot { connection: ConnState::Rejected(code), ..Snapshot::default() };
        app.ends.state.send(snap).unwrap();
    }

    /// Refused by a newer server: one click checks, the next installs, right there (and
    /// only there: the banner stays away). Nothing is asked of GitHub before the click.
    #[test]
    fn refused_by_a_newer_server_the_update_installs_from_the_refusal() {
        let url = release_with_installer(b"the new installer", good_sums);
        let mut app = testing::app_asking(testing::config(), url);
        refused_by(&app, sppy_proto::PROTOCOL_VERSION + 1);
        app.harness.run();
        assert!(app.harness.query_by_label_contains("Update this app to join").is_some());
        app.harness.get_by_label("Check for updates").click();
        app.wait_for_label("Install and restart");
        assert_eq!(app.harness.query_all_by_label("Install and restart").count(), 1);
        app.harness.get_by_label("Install and restart").click();
        app.wait_for_label("Closing to install the update");
        assert_eq!(app.launched.lock().unwrap().len(), 1);
    }

    #[test]
    fn refused_by_a_newer_server_without_a_newer_release_says_so() {
        let (url, hits) = testing::http_answering(SAME);
        let mut app = testing::app_asking(testing::config(), url);
        refused_by(&app, sppy_proto::PROTOCOL_VERSION + 1);
        app.harness.run();
        assert_eq!(hits.load(Ordering::SeqCst), 0, "asked before the click");
        app.harness.get_by_label("Check for updates").click();
        app.wait_for_label("You have the latest release");
    }

    /// An install that does not update itself only links to the release.
    #[test]
    fn refused_by_a_newer_server_elsewhere_links_to_the_release() {
        let (url, hits) = testing::http_answering(NEWER);
        let mut app = testing::app_without_updates(testing::config(), url);
        refused_by(&app, sppy_proto::PROTOCOL_VERSION + 1);
        app.harness.run();
        assert!(app.harness.query_by_label("Get the latest sppy").is_some());
        assert!(app.harness.query_by_label("Check for updates").is_none());
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    /// An older server is the host's to update: nothing to do here.
    #[test]
    fn refused_by_an_older_server_asks_the_host() {
        let (url, _) = testing::http_answering(NEWER);
        let mut app = testing::app_asking(testing::config(), url);
        refused_by(&app, sppy_proto::PROTOCOL_VERSION - 1);
        app.harness.run();
        assert!(app.harness.query_by_label_contains("Ask the host to update").is_some());
        assert!(app.harness.query_by_label("Check for updates").is_none());
        assert!(app.harness.query_by_label("Get the latest sppy").is_none());
    }

    /// AUR, a build from source, an unpacked archive: no checking, no card, no banner,
    /// even with the setting on.
    #[test]
    fn an_install_that_does_not_update_itself_never_asks() {
        let (url, hits) = testing::http_answering(NEWER);
        let mut app = testing::app_without_updates(checking_config(), url);
        for _ in 0..20 {
            app.harness.step();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        app.harness.state_mut().ui.settings_open = true;
        app.harness.run();
        assert!(app.harness.query_by_label("Check now").is_none());
        assert!(app.harness.query_by_label_contains("is available").is_none());
    }

    /// The click came with no room to leave; the download took a while.
    #[test]
    fn a_room_joined_during_the_download_is_asked_about() {
        let url = release_with_installer(b"the new installer", good_sums);
        let mut app = testing::app_asking(checking_config(), url);
        app.wait_for_label("sppy 99.0.0 is available");
        let ctx = app.harness.ctx.clone();
        super::install_found(app.harness.state_mut(), &ctx);
        app.ends.state.send(testing::in_room(1, "bob")).unwrap();
        app.wait_for_label("you leave the room");
        assert!(app.launched.lock().unwrap().is_empty());
        app.harness.get_by_label("Cancel").click();
        app.harness.run();

        // Downloaded already: installed as soon as it is wanted.
        app.harness.get_by_label("Install and restart").click();
        app.harness.run();
        app.harness.get_by_label("Close and install").click();
        app.wait_for_label("Closing to install the update");
        let launched = app.launched.lock().unwrap().clone();
        assert_eq!(launched.len(), 1);
        assert_eq!(std::fs::read(&launched[0]).unwrap(), b"the new installer");
    }
}

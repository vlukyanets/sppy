//! Settings window. Saved to client.toml; player and sync settings apply on the next launch.

mod downloads;
mod fields;
mod folders;
mod hosting;
mod links;
mod player;
mod sync;

use std::path::Path;

use sppy_client_core::api::{Snapshot, UiCommand};
use sppy_client_core::config::{ClientConfig, SyncParams};

use self::fields::Drafts;
use super::{args, theme};
use crate::app::SppyApp;
use crate::picker::Pick;

/// Why Save is off: a field with text that is no valid value, or thresholds that break
/// their rules.
fn save_blocker(
    drafts: &Drafts,
    advanced: &SyncParams,
    ytdlp_options_text: &str,
    extra_args_text: &str,
) -> Option<String> {
    if drafts.values().any(|d| d.error.is_some())
        || player::ytdlp_options(ytdlp_options_text).is_err()
        || args::split(extra_args_text).is_err()
    {
        return Some("Fix the values in red to save.".into());
    }
    let problem = advanced.problems().into_iter().next()?;
    Some(format!("Sync settings: {}", problem.message))
}

/// Below the settings, which scroll, in line with their cards: Save, "Reset to defaults", and
/// what Save does or why it cannot. Whether to save, and to reset.
fn footer(ui: &mut egui::Ui, blocker: Option<String>, confirming: &mut bool) -> (bool, bool) {
    let mut save = false;
    let margin = egui::Margin { left: 16, right: 16, top: 4, bottom: 12 };
    let reset = egui::Frame::new().inner_margin(margin).show(ui, |ui| {
        ui.separator();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            save = ui.add_enabled(blocker.is_none(), theme::primary("Save")).clicked();
            *confirming |= ui
                .add_enabled(!*confirming, egui::Button::new("Reset to defaults"))
                .on_hover_text("Player, yt-dlp, sync, downloads and the hosting address")
                .clicked();
        });
        ui.add_space(2.0);
        match blocker {
            Some(blocker) => {
                ui.colored_label(super::RED, blocker);
            }
            None => theme::muted(
                ui,
                "Downloads and the dead band change when sppy starts again, hosting at the \
                 next Become host, the rest on Save.",
            ),
        }
        *confirming && reset_question(ui, confirming)
    });
    (save, reset.inner)
}

/// "Reset to defaults" was clicked: asked once more; whether it was confirmed.
fn reset_question(ui: &mut egui::Ui, confirming: &mut bool) -> bool {
    ui.add_space(4.0);
    let mut confirmed = false;
    theme::callout(ui, super::YELLOW, |ui| {
        ui.label(
            "Set the player, yt-dlp, sync, downloads and the hosting address back to their \
             defaults and save? Your name, servers, media folders, trusted sites and addresses \
             stay.",
        );
        ui.horizontal(|ui| {
            if ui.button("Reset").clicked() {
                confirmed = true;
                *confirming = false;
            }
            if ui.button("Cancel").clicked() {
                *confirming = false;
            }
        });
    });
    confirmed
}

/// The Settings window's own copy of the config, and what is typed into its fields: Save
/// makes it the config, closing the window drops it.
pub struct Edited {
    pub config: ClientConfig,
    extra_args: String,
    /// The yt-dlp options as typed.
    ytdlp_options: String,
    audio_languages: String,
    subtitle_languages: String,
    numbers: Drafts,
    /// "Add folder…" was refused.
    folder_error: Option<String>,
    /// "Reset to defaults" was clicked: asked once more.
    confirm_reset: bool,
}

impl Edited {
    /// Add a folder to "My media folders", or say why not.
    pub fn share(&mut self, path: &Path) {
        let shared = &mut self.config.host.media;
        self.folder_error = match folders::folder_to_share(shared, path) {
            Ok(root) => {
                shared.push(root);
                None
            }
            Err(e) => Some(e),
        };
    }

    fn new(config: &ClientConfig) -> Edited {
        let p = &config.player;
        Edited {
            extra_args: args::join(&p.program().extra_args),
            ytdlp_options: args::join(&p.ytdlp.options),
            audio_languages: p.audio_languages.join(", "),
            subtitle_languages: p.subtitle_languages.join(", "),
            numbers: Drafts::new(),
            folder_error: None,
            confirm_reset: false,
            config: config.clone(),
        }
    }
}

/// What was clicked in the cards.
#[derive(Default)]
struct Asked {
    restart: bool,
    pick_folder: bool,
    rescan: bool,
    check_now: bool,
    install: bool,
}

pub fn show(app: &mut SppyApp, ctx: &egui::Context, snap: &Snapshot) {
    if !app.ui.settings_open {
        // Looked up again the next time Settings open (it may change outside the app).
        app.ui.link_handler = None;
        // Edits not saved are dropped: the window shows the settings again next time.
        app.ui.settings = None;
        return;
    }
    if app.ui.link_handler.is_none() {
        app.ui.link_handler = Some(crate::links::is_registered());
    }
    let mut edited = app.ui.settings.take().unwrap_or_else(|| Edited::new(&app.config));
    let mut open = app.ui.settings_open;
    let (mut save, mut reset) = (false, false);
    let mut asked = Asked::default();
    let screen = ctx.content_rect();
    egui::Window::new("Settings")
        .open(&mut open)
        .collapsible(false)
        .default_size([680.0, (screen.height() - 120.0).clamp(360.0, 760.0)])
        .default_pos(screen.center())
        .pivot(egui::Align2::CENTER_CENTER)
        .show(ctx, |ui| {
            let blocker = save_blocker(
                &edited.numbers,
                &edited.config.advanced,
                &edited.ytdlp_options,
                &edited.extra_args,
            );
            let footer_height =
                |ui: &egui::Ui, id| egui::PanelState::load(ui.ctx(), id).map(|p| p.size().y);
            let footer_id = ui.scope_id().with_salt(egui::IdSalt::new("settings-footer"));
            let before = footer_height(ui, footer_id);
            egui::Panel::bottom("settings-footer")
                .frame(egui::Frame::NONE)
                .show_separator_line(false)
                .show(ui, |ui| (save, reset) = footer(ui, blocker, &mut edited.confirm_reset));
            if before.is_some() && before != footer_height(ui, footer_id) {
                // It was placed by its height of before: too low, or with a gap below it. The
                // window must not shrink by that gap.
                ui.expand_to_include_rect(ui.max_rect());
                ui.ctx().request_discard("the height below the settings changed");
            }
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| asked = cards(app, ui, snap, &mut edited));
        });
    app.ui.settings_open = open;
    if reset {
        edited = Edited::new(&edited.config.with_default_settings());
        save = true;
    }
    if asked.pick_folder {
        app.pick(ctx, Pick::Folder);
    }
    if asked.check_now {
        app.updates.check(app.rt.handle(), ctx);
    }
    if asked.install {
        super::updates::install_found(app, ctx);
    }
    if save {
        app.config = edited.config.clone();
    }
    app.ui.settings = Some(edited);
    if save {
        app.save_config();
        app.send(UiCommand::SetCatchUp(app.config.player.catch_up));
        app.send(UiCommand::SetOffset(app.config.player.offset_ms));
        app.send(UiCommand::SetTrustedSites(app.config.trusted_sites.clone()));
        app.send(UiCommand::SetTrackLanguages(app.config.track_languages()));
    }
    if save || asked.rescan {
        app.apply_media_folders(asked.rescan);
    }
    if save && let Some(host) = app.host() {
        host.set_media_folders(app.config.host.media.clone());
    }
    if asked.restart || (save && app.config.player_setup() != app.player_setup) {
        app.restart_player();
    }
}

/// All the cards, one below the other.
fn cards(app: &mut SppyApp, ui: &mut egui::Ui, snap: &Snapshot, edited: &mut Edited) -> Asked {
    let mut asked = Asked::default();
    let commands = app.handle.commands.clone();
    let send = |cmd| {
        let _ = commands.send(cmd);
    };
    let c = &mut edited.config;
    asked.restart = player::player_card(
        ui,
        &mut c.player,
        &mut c.trusted_sites,
        &mut edited.audio_languages,
        &mut edited.subtitle_languages,
        &mut edited.extra_args,
    );
    player::ytdlp_card(ui, &mut c.player.ytdlp, &mut edited.ytdlp_options);
    folders::card(ui, edited, app.picker.is_free(), snap.local.indexed_files, &mut asked);
    if snap.is_host
        && app.host().is_none()
        && let Some(server) = &snap.server_folders
    {
        folders::server_folders(&mut app.ui.room, &send, ui, server, snap.connected());
    }
    links::card(ui, &mut app.ui);
    downloads::card(ui, edited, snap.local.cache_used_bytes, &send);
    hosting::card(ui, edited, &app.ui.local_ips);
    sync::card(ui, edited, &app.ui.config_problems);
    if app.updates.updater.is_some() {
        let action = super::updates::card(ui, &mut edited.config.check_updates, &app.updates);
        asked.check_now = action.check_now;
        asked.install = action.install;
    }
    super::about::card(ui, &mut app.ui.licenses);
    asked
}

#[cfg(test)]
mod tests {
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};

    use super::*;

    /// In a wide window the other edge is far from where one looks.
    #[test]
    fn reset_is_next_to_save() {
        let mut h = Harness::builder().with_size([1800.0, 240.0]).build_ui(|ui| {
            theme::apply(ui.ctx());
            footer(ui, None, &mut false);
        });
        h.run();
        let rect = |label| h.get_by_role_and_label(Role::Button, label).rect();
        let gap = rect("Reset to defaults").left() - rect("Save").right();
        assert!((1.0..40.0).contains(&gap), "{gap}");
    }

    #[test]
    fn reset_asks_first() {
        let mut h = Harness::builder().with_size([600.0, 240.0]).build_ui_state(
            |ui, s: &mut (bool, u32)| {
                theme::apply(ui.ctx());
                if footer(ui, None, &mut s.0).1 {
                    s.1 += 1;
                }
            },
            (false, 0),
        );
        h.run();
        h.get_by_role_and_label(Role::Button, "Reset to defaults").click();
        h.run();
        assert_eq!(h.state().1, 0, "not yet");
        h.get_by_role_and_label(Role::Button, "Cancel").click();
        h.run();
        assert_eq!(*h.state(), (false, 0), "cancelled");
        h.get_by_role_and_label(Role::Button, "Reset to defaults").click();
        h.run();
        h.get_by_role_and_label(Role::Button, "Reset").click();
        h.run();
        assert_eq!(*h.state(), (false, 1), "reset once, the question gone");
    }

    /// From client.toml, where they are a list; a change next to them leaves them whole.
    #[test]
    fn arguments_with_spaces_stay_whole() {
        let mut config = crate::testing::config();
        config.player.mpv.extra_args = vec!["--title=My films".into()];
        config.player.ytdlp.options = vec!["--user-agent".into(), "A browser".into()];
        let mut app = crate::testing::app(config);
        app.harness.state_mut().ui.settings_open = true;
        app.harness.run();
        for (label, text) in [("Extra arguments", " --mute"), ("Options", " --no-mtime")] {
            app.harness.get_by_role_and_label(Role::TextInput, label).scroll_to_me();
            app.harness.run();
            let field = app.harness.get_by_role_and_label(Role::TextInput, label);
            field.focus();
            field.type_text(text);
            app.harness.run();
        }
        click(&mut app, "Save");
        let player = saved(&app).player;
        assert_eq!(player.mpv.extra_args, ["--title=My films", "--mute"]);
        assert_eq!(player.ytdlp.options, ["--user-agent", "A browser", "--no-mtime"]);
    }

    #[test]
    fn a_quote_left_open_is_named_and_not_saved() {
        let mut app = crate::testing::app(crate::testing::config());
        app.harness.state_mut().ui.settings_open = true;
        app.harness.run();
        let field = app.harness.get_by_role_and_label(Role::TextInput, "Extra arguments");
        field.focus();
        field.type_text("--title=\"My films");
        app.harness.run();
        app.harness.get_by_label("A quote (\") is not closed");
        let save = app.harness.get_by_role_and_label(Role::Button, "Save");
        assert!(save.accesskit_node().is_disabled());
    }

    /// The settings are longer than any window: Save and why it is off stay in view.
    #[test]
    fn save_is_in_view_wherever_the_settings_are_scrolled_to() {
        for size in [egui::vec2(640.0, 420.0), egui::vec2(980.0, 640.0)] {
            let mut app = crate::testing::app(crate::testing::config());
            app.harness.set_size(size);
            app.harness.state_mut().ui.settings_open = true;
            app.harness.run();
            for setting in ["mpv path", "Third-party licenses", "Port"] {
                app.harness.get_by_label(setting).scroll_to_me();
                app.harness.run();
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
                let rect = |label: &str| app.harness.get_by_label(label).rect();
                let (save, reset) = (rect("Save"), rect("Reset to defaults"));
                assert!(screen.contains_rect(save.union(reset)), "{size}, {setting}: {save:?}");
                let shown = rect(setting);
                assert!(shown.bottom() <= save.top(), "{size}, {setting}: {shown:?}, {save:?}");
            }
        }
    }

    /// The question changes the height of what is below the settings.
    #[test]
    fn save_and_the_reset_question_stay_in_the_window() {
        for size in [egui::vec2(640.0, 420.0), egui::vec2(980.0, 640.0)] {
            let mut app = crate::testing::app(crate::testing::config());
            app.harness.set_size(size);
            app.harness.state_mut().ui.settings_open = true;
            app.harness.run();
            for (button, shown) in
                [("Reset to defaults", &["Save", "Reset", "Cancel"][..]), ("Cancel", &["Save"])]
            {
                app.harness.get_by_role_and_label(Role::Button, button).click();
                app.harness.step();
                // The click is seen by now. Every frame from here on is a whole one.
                for frame in 0..4 {
                    app.harness.step();
                    let window = app.harness.get_by_role_and_label(Role::Window, "Settings").rect();
                    for label in shown {
                        let rect = app.harness.get_by_role_and_label(Role::Button, label).rect();
                        assert!(
                            window.contains_rect(rect),
                            "{size}, {frame} after {button}: {label} at {rect:?} in {window:?}"
                        );
                    }
                }
            }
        }
    }

    fn type_offset(app: &mut crate::testing::TestApp, text: &str) {
        app.harness.state_mut().ui.settings_open = true;
        app.harness.run();
        app.harness.get_by_label("My offset").scroll_to_me();
        app.harness.run();
        let field = app.harness.get_by_role_and_label(Role::TextInput, "My offset");
        field.focus();
        field.type_text(text);
        app.harness.run();
    }

    fn click(app: &mut crate::testing::TestApp, button: &str) {
        app.harness.get_by_role_and_label(Role::Button, button).scroll_to_me();
        app.harness.run();
        app.harness.get_by_role_and_label(Role::Button, button).click();
        app.harness.run();
    }

    fn saved(app: &crate::testing::TestApp) -> sppy_client_core::config::ClientConfig {
        let path = &app.harness.state().paths.config_file;
        sppy_client_core::config::ClientConfig::load_or_default(path).unwrap()
    }

    /// The window goes on while the system's one to pick a folder is open.
    #[test]
    fn a_folder_is_picked_while_settings_go_on() {
        let films = tempfile::tempdir().unwrap();
        let mut app = crate::testing::app(crate::testing::config());
        let mut answers = app.answer_picks();
        app.harness.state_mut().ui.settings_open = true;
        app.harness.run();
        click(&mut app, "Add folder…");
        let (pick, answer) = answers.try_recv().expect("asked for a folder");
        assert_eq!(pick, Pick::Folder);
        let add = app.harness.get_by_role_and_label(Role::Button, "Add folder…");
        assert!(add.accesskit_node().is_disabled(), "one at a time");
        answer.send(Some(films.path().into())).unwrap();
        app.wait_for_label(films.path().to_str().unwrap());
        click(&mut app, "Save");
        assert_eq!(saved(&app).host.media[0].path, films.path());

        // Closed without picking one: it can be opened again.
        click(&mut app, "Add folder…");
        answers.try_recv().unwrap().1.send(None).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !app.harness.state().picker.is_free() {
            assert!(std::time::Instant::now() < deadline);
            app.harness.step();
        }
        assert_eq!(app.harness.state().ui.settings.as_ref().unwrap().config.host.media.len(), 1);
    }

    /// Whatever saves the config next must not save them after all.
    #[test]
    fn settings_closed_without_save_are_dropped() {
        let mut app = crate::testing::app(crate::testing::config());
        type_offset(&mut app, "5000");
        app.harness.state_mut().ui.settings_open = false;
        app.harness.run();
        app.harness.state_mut().trust_site("example.org");
        assert_eq!(saved(&app).player.offset_ms, 0);
        assert_eq!(saved(&app).trusted_sites, ["example.org"]);
        assert_eq!(app.harness.state().config.player.offset_ms, 0);
        // Opened again, the window shows what is set.
        type_offset(&mut app, "7");
        click(&mut app, "Save");
        assert_eq!(saved(&app).player.offset_ms, 7);
        assert!(app.sent().contains(&UiCommand::SetOffset(7)), "the session gets it at once");
    }

    /// What changes elsewhere while the window is open is saved without its edits, and its
    /// Save does not undo it.
    #[test]
    fn a_change_made_elsewhere_and_the_open_window_keep_out_of_each_others_way() {
        let mut app = crate::testing::app(crate::testing::config());
        type_offset(&mut app, "5000");
        app.harness.state_mut().trust_site("example.org");
        app.harness.state_mut().remember_server("sppys://example.org/x");
        app.harness.run();
        assert_eq!(saved(&app).player.offset_ms, 0);
        click(&mut app, "Save");
        let saved = saved(&app);
        assert_eq!(saved.player.offset_ms, 5000);
        assert_eq!(saved.trusted_sites, ["example.org"]);
        assert_eq!(saved.servers.len(), 1);
    }

    #[test]
    fn restarting_the_player_saves_nothing() {
        let mut app = crate::testing::app(crate::testing::config());
        type_offset(&mut app, "5000");
        click(&mut app, "Restart player");
        assert!(app.sent().contains(&UiCommand::RestartPlayer));
        assert_eq!(saved(&app).player.offset_ms, 0);
        assert_eq!(app.harness.state().config.player.offset_ms, 0);
    }

    /// "Your media folders and trusted sites stay": those the window shows.
    #[test]
    fn reset_applies_and_saves_the_defaults() {
        let mut config = crate::testing::config();
        config.player.offset_ms = 300;
        config.trusted_sites = vec!["example.org".into()];
        let mut app = crate::testing::app(config);
        app.harness.state_mut().ui.settings_open = true;
        app.harness.run();
        click(&mut app, "Reset to defaults");
        let cancel = app.harness.get_by_role_and_label(Role::Button, "Cancel").rect();
        let window = app.harness.get_by_role_and_label(Role::Window, "Settings").rect();
        assert!(window.contains_rect(cancel), "the question is in view: {cancel:?}, {window:?}");
        click(&mut app, "Reset");
        assert!(app.sent().contains(&UiCommand::SetOffset(0)));
        assert_eq!(saved(&app).player.offset_ms, 0);
        assert_eq!(saved(&app).trusted_sites, ["example.org"]);
    }
}

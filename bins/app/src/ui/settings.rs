//! Settings window. Saved to client.toml; player and sync settings apply on the next launch.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use sppy_client_core::api::{ClientHandle, ServerFolders, Snapshot, UiCommand};
use sppy_client_core::config::{
    CatchUp, ClientConfig, MsField, PlayerConfig, SyncParams, YtDlpConfig,
};
use sppy_client_core::netaddr;
use sppy_common::config::MediaRoot;
use sppy_common::folders;
use sppy_player::any::PlayerKind;
use sppy_proto::{FolderAdding, MediaFolderProblem};

use super::numbers::{self, Draft};
use super::{args, theme};
use crate::app::{SppyApp, UiState};
use crate::picker::Pick;

/// A path that may be long: cut with "…" to the room left (full path on hover), so it
/// does not widen the window and push the hints out of sight.
fn path_label(ui: &mut egui::Ui, path: &str) {
    ui.add(egui::Label::new(path).truncate()).on_hover_text(path);
}

/// `ru, en` or `ru en` → `["ru", "en"]`.
fn language_list(text: &str) -> Vec<String> {
    text.split([',', ' ']).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

/// Two columns: labels on the left, all of the same width.
fn form(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id).num_columns(2).min_col_width(150.0).spacing([12.0, 8.0]).show(ui, add);
}

fn wide_edit(ui: &mut egui::Ui, text: &mut String, hint: &str) -> egui::Response {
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
fn number_field<T: Copy>(
    ui: &mut egui::Ui,
    label: &'static str,
    drafts: &mut HashMap<&'static str, Draft>,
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
            edit = edit.text_color(super::RED);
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
            ui.colored_label(super::RED, e);
        }
    });
}

fn ms_field(
    ui: &mut egui::Ui,
    label: &'static str,
    drafts: &mut HashMap<&'static str, Draft>,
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
fn offset_field(ui: &mut egui::Ui, drafts: &mut HashMap<&'static str, Draft>, value: &mut i64) {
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
fn dead_band_field(
    ui: &mut egui::Ui,
    drafts: &mut HashMap<&'static str, Draft>,
    p: &mut SyncParams,
) {
    let (lowest, highest) = MsField::DeadBand.limits();
    let min = lowest.max(p.speed_exit_ms + 1);
    ms_field(ui, MsField::DeadBand.label(), drafts, &mut p.dead_band_ms, (min, highest));
}

/// Why Save is off: a field with text that is no valid value, or thresholds that break
/// their rules.
fn save_blocker(
    drafts: &HashMap<&'static str, Draft>,
    advanced: &SyncParams,
    ytdlp_options_text: &str,
    extra_args_text: &str,
) -> Option<String> {
    if drafts.values().any(|d| d.error.is_some())
        || ytdlp_options(ytdlp_options_text).is_err()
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

/// The heights offered for "Best quality"; a value from client.toml outside them is shown too.
const MAX_HEIGHTS: [Option<u32>; 4] = [None, Some(1080), Some(720), Some(480)];

fn height_text(h: Option<u32>) -> String {
    h.map_or_else(|| "The best there is".to_owned(), |h| format!("Up to {h}p"))
}

/// The yt-dlp options typed in `text`, or why they cannot be used.
fn ytdlp_options(text: &str) -> Result<Vec<String>, String> {
    let words = args::split(text)?;
    sppy_player::ytdl::raw_options(&words)?;
    Ok(words)
}

/// yt-dlp: where it is, the best quality to pick and more options. `options_text` is the
/// typed text; the setting changes only while it is valid.
fn ytdlp_card(ui: &mut egui::Ui, y: &mut YtDlpConfig, options_text: &mut String) {
    let about = "Finds the video behind a link to YouTube and other sites, for either player. \
                 It also reads its own config file (yt-dlp/config in your config folder).";
    theme::card(ui, "yt-dlp", Some(about), |ui| {
        form(ui, "ytdlp", |ui| {
            let label = ui.label("yt-dlp path");
            let mut path = y.path.display().to_string();
            if wide_edit(ui, &mut path, "found automatically").labelled_by(label.id).changed() {
                y.path = PathBuf::from(path.trim());
            }
            ui.end_row();
            ui.label("Quality");
            egui::ComboBox::from_id_salt("ytdlp-height")
                .selected_text(height_text(y.max_height))
                .show_ui(ui, |ui| {
                    for h in MAX_HEIGHTS {
                        ui.selectable_value(&mut y.max_height, h, height_text(h));
                    }
                })
                .response
                .on_hover_text("A lower cap helps a slow connection or computer");
            ui.end_row();
            let label = ui.label("Options");
            ui.vertical(|ui| {
                let edit = wide_edit(ui, options_text, "e.g. --cookies-from-browser firefox")
                    .labelled_by(label.id);
                let parsed = ytdlp_options(options_text);
                if edit.changed()
                    && let Ok(words) = &parsed
                {
                    y.options = words.clone();
                }
                if let Err(e) = parsed {
                    ui.colored_label(super::RED, e);
                }
            });
            ui.end_row();
        });
        theme::muted(ui, "Save restarts the player when these change.");
    });
}

/// Settings every player shares (`[player]` in client.toml). Returns whether Restart
/// player was clicked. `extra_args` is reloaded when another player is chosen: each keeps
/// its own.
fn player_card(
    ui: &mut egui::Ui,
    p: &mut PlayerConfig,
    trusted_sites: &mut Vec<String>,
    audio_languages: &mut String,
    subtitle_languages: &mut String,
    extra_args: &mut String,
) -> bool {
    let mut restart = false;
    theme::card(ui, "Player", None, |ui| {
        form(ui, "player-choice", |ui| {
            let label = ui.label("Player");
            let mut kind = p.kind();
            egui::ComboBox::from_id_salt("player-kind")
                .selected_text(kind.name())
                .show_ui(ui, |ui| {
                    for k in PlayerKind::ALL {
                        ui.selectable_value(&mut kind, k, k.name());
                    }
                })
                .response
                .labelled_by(label.id);
            if kind != p.kind() {
                p.set_kind(kind);
                *extra_args = args::join(&p.program().extra_args);
            }
            ui.end_row();
        });
        ui.add_space(6.0);
        program_settings(ui, p, extra_args);
        ui.add_space(8.0);
        form(ui, "player-shared", |ui| {
            ui.label("Catching up");
            egui::ComboBox::from_id_salt("catch-up")
                .selected_text(catch_up_text(p.catch_up))
                .show_ui(ui, |ui| {
                    for m in [CatchUp::Speed, CatchUp::Jumps, CatchUp::Off] {
                        ui.selectable_value(&mut p.catch_up, m, catch_up_text(m));
                    }
                })
                .response
                .on_hover_text(catch_up_hint(p.catch_up));
            ui.end_row();
            let label = ui.label("Audio languages");
            let edit = wide_edit(ui, audio_languages, "e.g. ja, en (first one wins)");
            if edit.labelled_by(label.id).changed() {
                p.audio_languages = language_list(audio_languages);
            }
            ui.end_row();
            let label = ui.label("Subtitle languages");
            let edit = wide_edit(ui, subtitle_languages, "e.g. ru, en (first one wins)");
            if edit.labelled_by(label.id).changed() {
                p.subtitle_languages = language_list(subtitle_languages);
            }
            ui.end_row();
        });
        ui.horizontal(|ui| {
            restart = ui.button("Restart player").clicked();
            theme::muted(ui, "Save restarts the player when its settings change.");
        });
        if !trusted_sites.is_empty() {
            ui.add_space(6.0);
            theme::muted(ui, "Links to these sites play without asking (✕ to ask again):");
            ui.horizontal_wrapped(|ui| {
                let mut remove = None;
                for (i, site) in trusted_sites.iter().enumerate() {
                    if ui.button(format!("{site}  ✕")).clicked() {
                        remove = Some(i);
                    }
                }
                if let Some(i) = remove {
                    trusted_sites.remove(i);
                }
            });
        }
    });
    restart
}

/// The chosen player's own settings (`[player.mpv]`, `[player.vlc]`), set apart right
/// under the choice: they change with it. The other player keeps its own until it is
/// chosen again. The fields stay in the column of the card's other fields.
fn program_settings(ui: &mut egui::Ui, p: &mut PlayerConfig, extra_args: &mut String) {
    const INSET: i8 = 8;
    let kind = p.kind();
    egui::Frame::new()
        .fill(ui.visuals().extreme_bg_color.gamma_multiply(0.5))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(INSET, 8))
        .outer_margin(egui::Margin { left: -INSET, right: -INSET, ..Default::default() })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            form(ui, "player-program", |ui| {
                let label = ui.label(format!("{} path", kind.name()));
                let mut path = p.program().path.display().to_string();
                if wide_edit(ui, &mut path, kind.id()).labelled_by(label.id).changed() {
                    p.program_mut().path = path.into();
                }
                ui.end_row();
                let label = ui.label("Extra arguments");
                let hint = match kind {
                    PlayerKind::Mpv => "e.g. --volume=70 --title=\"My films\"",
                    PlayerKind::Vlc => "e.g. --no-sub-autodetect-file",
                };
                ui.vertical(|ui| {
                    let edit = wide_edit(ui, extra_args, hint).labelled_by(label.id);
                    match args::split(extra_args) {
                        Ok(words) if edit.changed() => p.program_mut().extra_args = words,
                        Ok(_) => {}
                        Err(e) => {
                            ui.colored_label(super::RED, e);
                        }
                    }
                });
                ui.end_row();
            });
            if kind == PlayerKind::Vlc {
                theme::muted(
                    ui,
                    "sppy puts its control module (sppy.lua) into VLC's Lua folder. Web \
                     links need yt-dlp, as with mpv.",
                );
            }
        });
}

fn catch_up_text(m: CatchUp) -> &'static str {
    match m {
        CatchUp::Speed => "Speed up or slow down",
        CatchUp::Jumps => "Jump",
        CatchUp::Off => "Leave my player alone",
    }
}

fn catch_up_hint(m: CatchUp) -> &'static str {
    match m {
        CatchUp::Speed => {
            "A few percent faster or slower until the player is back with the room; a jump \
             only when it is far off. When the host picked Room waits, the room pauses for \
             you instead if you are 1 to 10 seconds behind."
        }
        CatchUp::Jumps => {
            "The player jumps to the room when it is half a second off. For players that \
             cannot change speed, or when a change of tempo would be heard. When the host \
             picked Room waits, the room pauses for you instead if you are 1 to 10 seconds \
             behind."
        }
        CatchUp::Off => {
            "sppy opens the items but does not play, pause or move your player, and what you \
             do in it stays there."
        }
    }
}

/// More than any disk holds; far less than client.toml can.
const MAX_CACHE_GB: u64 = 1_000_000;

/// The folder picked as one to share, or why it cannot be.
fn folder_to_share(shared: &[MediaRoot], path: &Path) -> Result<MediaRoot, String> {
    if path.to_str().is_none() {
        return Err("This folder's path is not valid Unicode: rename it to share it".into());
    }
    folders::new_folder(shared, path, None).map_err(|e| match e {
        MediaFolderProblem::AlreadyShared => "This folder is already in the list".into(),
        _ => "Cannot read this folder".into(),
    })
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
    numbers: HashMap<&'static str, Draft>,
    /// "Add folder…" was refused.
    folder_error: Option<String>,
    /// "Reset to defaults" was clicked: asked once more.
    confirm_reset: bool,
}

impl Edited {
    /// Add a folder to "My media folders", or say why not.
    pub fn share(&mut self, path: &Path) {
        let shared = &mut self.config.host.media;
        self.folder_error = match folder_to_share(shared, path) {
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
            numbers: HashMap::new(),
            folder_error: None,
            confirm_reset: false,
            config: config.clone(),
        }
    }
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
    let mut save = false;
    let mut reset = false;
    let mut restart = false;
    let mut rescan = false;
    let mut pick_folder = false;
    let mut check_now = false;
    let mut install = false;
    let checking = app.checking_for_updates();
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
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                let c = &mut edited.config;
                restart |= player_card(
                    ui,
                    &mut c.player,
                    &mut c.trusted_sites,
                    &mut edited.audio_languages,
                    &mut edited.subtitle_languages,
                    &mut edited.extra_args,
                );
                ytdlp_card(ui, &mut c.player.ytdlp, &mut edited.ytdlp_options);

                let about = "Videos here play from your disk instead of being downloaded. When you \
                         host, everyone sees them in the Library under the name on the left.";
                theme::card(ui, "My media folders", Some(about), |ui| {
                    let mut remove = None;
                    if !c.host.media.is_empty() {
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [180.0, 14.0],
                                egui::Label::new(
                                    egui::RichText::new("NAME IN LIBRARY")
                                        .small()
                                        .color(theme::MUTED),
                                ),
                            );
                            ui.label(egui::RichText::new("FOLDER").small().color(theme::MUTED));
                        });
                    }
                    for (i, r) in c.host.media.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut r.name)
                                    .margin(egui::Margin::symmetric(8, 4))
                                    .desired_width(172.0),
                            )
                            .on_hover_text(
                                "How this folder is called in the Library while you host",
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .button("✕")
                                        .on_hover_text("Remove from the list")
                                        .clicked()
                                    {
                                        remove = Some(i);
                                    }
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            path_label(ui, &r.path.display().to_string());
                                        },
                                    );
                                },
                            );
                        });
                    }
                    if let Some(i) = remove {
                        c.host.media.remove(i);
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        pick_folder = ui
                            .add_enabled(app.picker.is_free(), egui::Button::new("Add folder…"))
                            .clicked();
                        if ui
                            .button("Rescan")
                            .on_hover_text(
                                "Look through the folders again, e.g. after adding files",
                            )
                            .clicked()
                        {
                            rescan = true;
                        }
                        match snap.local.indexed_files {
                            None => theme::muted(ui, "Looking for video files…"),
                            Some(n) => theme::muted(ui, &format!("{n} video files found")),
                        }
                    });
                    if let Some(e) = &edited.folder_error {
                        ui.colored_label(super::RED, e);
                    }
                });

                if snap.is_host
                    && app.host().is_none()
                    && let Some(server) = &snap.server_folders
                {
                    server_folders(&mut app.ui, &app.handle, ui, server, snap.connected());
                }

                if let Some(Some(registered)) = app.ui.link_handler {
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
                            let result = if registered {
                                crate::links::unregister()
                            } else {
                                crate::links::register()
                            };
                            app.ui.link_handler_error = result.err();
                            app.ui.link_handler = None;
                        }
                        if let Some(e) = &app.ui.link_handler_error {
                            ui.colored_label(super::RED, e);
                        }
                    });
                }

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
                            ui.label(format!(
                                "{:.1} GB",
                                snap.local.cache_used_bytes as f64 / (1u64 << 30) as f64
                            ));
                            if ui.button("Clear cache").clicked() {
                                let _ = app.handle.commands.send(UiCommand::ClearCache);
                            }
                        });
                        ui.end_row();
                    });
                });

                theme::card(ui, "Hosting", Some("Used when you click Become host."), |ui| {
                    form(ui, "host", |ui| {
                        let h = &mut c.host;
                        ui.label("Listen on");
                        let options = netaddr::listen_options(&app.ui.local_ips, h.listen.ip());
                        let mut ip = h.listen.ip();
                        let current =
                            options.iter().find(|(o, _)| *o == ip).map(|(_, l)| l.clone());
                        egui::ComboBox::from_id_salt("listen-ip")
                            .selected_text(current.unwrap_or_default())
                            .width(260.0)
                            .show_ui(ui, |ui| {
                                for (o, label) in &options {
                                    ui.selectable_value(&mut ip, *o, label);
                                }
                            })
                            .response
                            .on_hover_text(
                                "Where the server accepts connections; all addresses by default",
                            );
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
                            h.public_address =
                                Some(public.trim().to_owned()).filter(|s| !s.is_empty());
                        }
                        ui.end_row();
                    });
                });

                theme::card(ui, "Sync", None, |ui| {
                    for p in &app.ui.config_problems {
                        ui.colored_label(super::YELLOW, p);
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

                if app.updater.is_some() {
                    let action = super::updates::card(
                        ui,
                        &mut c.check_updates,
                        checking,
                        app.ui.update.as_ref(),
                        app.ui.install.as_ref(),
                    );
                    check_now = action.check_now;
                    install = action.install;
                }
                super::about::card(ui, &mut app.ui.licenses);
            });
        });
    app.ui.settings_open = open;
    if pick_folder {
        app.pick(ctx, Pick::Folder);
    }
    if check_now {
        app.check_for_updates(ctx);
    }
    if install {
        app.install_update(ctx, false);
    }
    if reset {
        edited = Edited::new(&edited.config.with_default_settings());
        save = true;
    }
    if save {
        app.config = edited.config.clone();
        app.save_config();
        restart |= app.config.player_setup() != app.player_setup;
    }
    app.ui.settings = Some(edited);
    if save {
        app.send(UiCommand::SetCatchUp(app.config.player.catch_up));
        app.send(UiCommand::SetOffset(app.config.player.offset_ms));
        app.send(UiCommand::SetTrustedSites(app.config.trusted_sites.clone()));
        app.send(UiCommand::SetTrackLanguages(app.config.track_languages()));
    }
    if save || rescan {
        app.apply_media_folders(rescan);
    }
    if save && let Some(host) = app.host() {
        host.set_media_folders(app.config.host.media.clone());
    }
    if restart {
        app.restart_player();
    }
}

/// The folders of the server we are the host of (it runs elsewhere): paths on that machine.
fn server_folders(
    state: &mut UiState,
    handle: &ClientHandle,
    ui: &mut egui::Ui,
    server: &ServerFolders,
    connected: bool,
) {
    let send = |cmd| {
        let _ = handle.commands.send(cmd);
    };
    let about = "What the server shares with everyone. Paths are on the server's machine.";
    theme::card(ui, "Server folders", Some(about), |ui| {
        server_folder_list(state, &send, ui, server, connected)
    });
}

fn server_folder_list(
    state: &mut UiState,
    send: &dyn Fn(UiCommand),
    ui: &mut egui::Ui,
    server: &ServerFolders,
    connected: bool,
) {
    for f in &server.folders {
        ui.horizontal(|ui| {
            if server.editable
                && state.confirm_unshare.as_deref() != Some(f.name.as_str())
                && ui.button("✕").on_hover_text("Stop sharing this folder").clicked()
            {
                state.confirm_unshare = Some(f.name.clone());
            }
            ui.strong(&f.name);
            if !f.available {
                ui.colored_label(super::RED, "not found on the server");
            }
            path_label(ui, &f.path);
        });
        if server.editable && state.confirm_unshare.as_deref() == Some(f.name.as_str()) {
            ui.horizontal(|ui| {
                ui.label(format!("Stop sharing {} for everyone?", f.name));
                if ui.add_enabled(connected, egui::Button::new("Yes")).clicked() {
                    send(UiCommand::RemoveServerFolder { name: f.name.clone() });
                    state.confirm_unshare = None;
                }
                if ui.button("No").clicked() {
                    state.confirm_unshare = None;
                }
            });
        }
    }
    if !server.editable {
        ui.weak("Changing them from the app is turned off in the server's server.toml.");
        return;
    }
    let hint = match &server.adding {
        FolderAdding::NoMediaRoot => {
            ui.weak("To share more folders from here, set media_root in the server's server.toml.");
            return;
        }
        FolderAdding::Within { root } => {
            ui.weak(format!("New folders must be inside {root}"));
            std::path::Path::new(root).join("Movies").to_string_lossy().into_owned()
        }
        FolderAdding::Anywhere => "/srv/media/Movies".to_owned(),
    };
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.server_folder_path)
                .hint_text(hint)
                .desired_width(220.0),
        );
        ui.add(
            egui::TextEdit::singleline(&mut state.server_folder_name)
                .hint_text("Name (optional)")
                .desired_width(110.0),
        );
        let path = state.server_folder_path.trim().to_owned();
        if ui
            .add_enabled(connected && !path.is_empty(), egui::Button::new("Share"))
            .on_hover_text("Share this folder of the server's machine")
            .clicked()
        {
            let name = Some(state.server_folder_name.trim().to_owned()).filter(|n| !n.is_empty());
            send(UiCommand::AddServerFolder { path, name });
            state.server_folder_path.clear();
            state.server_folder_name.clear();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};

    struct Sync {
        drafts: HashMap<&'static str, Draft>,
        params: SyncParams,
    }

    fn sync() -> Harness<'static, Sync> {
        let state = Sync { drafts: HashMap::new(), params: SyncParams::default() };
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

    #[derive(Default)]
    struct Player {
        config: PlayerConfig,
        trusted: Vec<String>,
        audio: String,
        subtitles: String,
        extra_args: String,
        restarts: u32,
    }

    fn player() -> Harness<'static, Player> {
        let mut h = Harness::builder().with_size([700.0, 600.0]).build_ui_state(
            |ui, s: &mut Player| {
                theme::apply(ui.ctx());
                let restart = player_card(
                    ui,
                    &mut s.config,
                    &mut s.trusted,
                    &mut s.audio,
                    &mut s.subtitles,
                    &mut s.extra_args,
                );
                s.restarts += u32::from(restart);
            },
            Player::default(),
        );
        h.run();
        h
    }

    /// The chosen player's own settings sit right under the choice, set apart from the
    /// shared ones that follow, and inside the same column.
    #[test]
    fn the_players_own_settings_follow_the_choice() {
        let mut h = player();
        let choice = h.get_by_role_and_label(Role::ComboBox, "Player").rect();
        let path = h.get_by_role_and_label(Role::TextInput, "mpv path").rect();
        let args = h.get_by_role_and_label(Role::TextInput, "Extra arguments").rect();
        let audio = h.get_by_role_and_label(Role::TextInput, "Audio languages").rect();
        assert!(path.top() > choice.bottom() && args.top() > path.bottom());
        assert!(audio.top() > args.bottom(), "the shared settings come after");
        assert_eq!(path.left(), audio.left(), "one column for the fields");
        assert_eq!(path.right(), audio.right());

        let args = h.get_by_role_and_label(Role::TextInput, "Extra arguments");
        args.focus();
        args.type_text("--volume=70");
        h.run();
        assert_eq!(h.state().config.mpv.extra_args, ["--volume=70"]);
        h.get_by_role_and_label(Role::Button, "Restart player").click();
        h.run();
        assert_eq!(h.state().restarts, 1);
    }

    #[test]
    fn the_fields_follow_the_player_chosen() {
        let mut h = player();
        h.state_mut().config.set_kind(PlayerKind::Vlc);
        h.state_mut().config.vlc.extra_args = vec!["--no-osd".into()];
        h.state_mut().extra_args = "--no-osd".into();
        h.run();
        assert!(h.query_by_role_and_label(Role::TextInput, "mpv path").is_none());
        h.get_by_role_and_label(Role::TextInput, "VLC path");
        let args = h.get_by_role_and_label(Role::TextInput, "Extra arguments");
        args.focus();
        args.type_text(" --fullscreen");
        h.run();
        assert_eq!(h.state().config.vlc.extra_args, ["--no-osd", "--fullscreen"]);
        assert!(h.state().config.mpv.extra_args.is_empty(), "mpv keeps its own");
    }

    struct YtDlp {
        config: YtDlpConfig,
        text: String,
    }

    fn ytdlp() -> Harness<'static, YtDlp> {
        let state = YtDlp { config: YtDlpConfig::default(), text: String::new() };
        let mut h = Harness::builder().with_size([700.0, 320.0]).build_ui_state(
            |ui, s: &mut YtDlp| {
                theme::apply(ui.ctx());
                ytdlp_card(ui, &mut s.config, &mut s.text);
            },
            state,
        );
        h.run();
        h
    }

    #[test]
    fn ytdlp_options_are_taken_only_while_they_make_sense() {
        let mut h = ytdlp();
        let options = h.get_by_role_and_label(Role::TextInput, "Options");
        options.focus();
        options.type_text("-f best");
        h.run();
        assert!(h.state().config.options.is_empty(), "a short option is not taken");
        h.get_by_label("-f: use the long form of yt-dlp options (--format, not -f)");
        assert!(
            save_blocker(&HashMap::new(), &SyncParams::default(), &h.state().text, "").is_some()
        );

        let mut h = ytdlp();
        let options = h.get_by_role_and_label(Role::TextInput, "Options");
        options.focus();
        options.type_text("--cookies-from-browser firefox");
        h.run();
        assert_eq!(h.state().config.options, ["--cookies-from-browser", "firefox"]);
        assert!(
            save_blocker(&HashMap::new(), &SyncParams::default(), &h.state().text, "").is_none()
        );
    }

    #[test]
    fn ytdlp_path_and_quality_are_set() {
        let mut h = ytdlp();
        let path = h.get_by_role_and_label(Role::TextInput, "yt-dlp path");
        path.focus();
        path.type_text("/opt/yt-dlp");
        h.run();
        h.get_by_role(Role::ComboBox).click();
        h.run();
        h.get_by_label("Up to 720p").click();
        h.run();
        assert_eq!(h.state().config.path, PathBuf::from("/opt/yt-dlp"));
        assert_eq!(h.state().config.max_height, Some(720));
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

    fn offset() -> Harness<'static, (HashMap<&'static str, Draft>, i64)> {
        let mut h = Harness::builder().with_size([520.0, 200.0]).build_ui_state(
            |ui, s: &mut (HashMap<&'static str, Draft>, i64)| {
                theme::apply(ui.ctx());
                form(ui, "offset", |ui| offset_field(ui, &mut s.0, &mut s.1));
            },
            // The field emptied, as if the "0" in it had been deleted.
            (HashMap::from([("My offset", Draft { text: String::new(), error: None })]), 0),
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

    #[test]
    fn languages_split_on_commas_and_spaces() {
        assert_eq!(language_list(" ru, en  ja,,"), ["ru", "en", "ja"]);
        assert!(language_list("  ").is_empty());
    }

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

    /// client.toml is text: such a path cannot be written into it.
    #[cfg(unix)]
    #[test]
    fn a_folder_whose_name_is_not_unicode_is_refused() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let odd = dir.path().join(std::ffi::OsStr::from_bytes(b"vid\xe9os"));
        std::fs::create_dir(&odd).unwrap();
        let refused = folder_to_share(&[], &odd).unwrap_err();
        assert!(refused.contains("rename"), "{refused}");
        assert!(folder_to_share(&[], dir.path()).is_ok());
    }

    /// The request would be dropped, and the path typed gone with it.
    #[test]
    fn a_folder_of_the_server_is_not_shared_without_a_connection() {
        use sppy_client_core::api::ConnState;
        let mut app = crate::testing::app(crate::testing::config());
        app.harness.set_size(egui::vec2(980.0, 2000.0));
        app.harness.state_mut().ui.settings_open = true;
        app.harness.state_mut().ui.server_folder_path = "/srv/films".into();
        let folders =
            ServerFolders { folders: vec![], editable: true, adding: FolderAdding::Anywhere };
        let online = Snapshot {
            is_host: true,
            server_folders: Some(folders),
            ..crate::testing::in_room(1, "bob")
        };
        let connection = ConnState::Reconnecting { attempt: 1, refused: None };
        for (snap, off) in [(online.clone(), false), (Snapshot { connection, ..online }, true)] {
            app.show(snap);
            let share = app.harness.get_by_role_and_label(Role::Button, "Share");
            assert_eq!(share.accesskit_node().is_disabled(), off);
        }
    }
}

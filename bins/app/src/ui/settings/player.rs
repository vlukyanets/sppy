//! The cards about the player and yt-dlp.

use std::path::PathBuf;

use sppy_client_core::config::{CatchUp, PlayerConfig, YtDlpConfig};
use sppy_player::any::PlayerKind;

use super::fields::{form, wide_edit};
use crate::ui::{RED, args, theme};

/// `ru, en` or `ru en` → `["ru", "en"]`.
fn language_list(text: &str) -> Vec<String> {
    text.split([',', ' ']).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

/// The heights offered for "Best quality"; a value from client.toml outside them is shown too.
const MAX_HEIGHTS: [Option<u32>; 4] = [None, Some(1080), Some(720), Some(480)];

fn height_text(h: Option<u32>) -> String {
    h.map_or_else(|| "The best there is".to_owned(), |h| format!("Up to {h}p"))
}

/// The yt-dlp options typed in `text`, or why they cannot be used.
pub(super) fn ytdlp_options(text: &str) -> Result<Vec<String>, String> {
    let words = args::split(text)?;
    sppy_player::ytdl::raw_options(&words)?;
    Ok(words)
}

/// yt-dlp: where it is, the best quality to pick and more options. `options_text` is the
/// typed text; the setting changes only while it is valid.
pub(super) fn ytdlp_card(ui: &mut egui::Ui, y: &mut YtDlpConfig, options_text: &mut String) {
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
            let list = egui::ComboBox::from_id_salt("ytdlp-height");
            theme::choice(ui, list, &mut y.max_height, &MAX_HEIGHTS, height_text)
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
                    ui.colored_label(RED, e);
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
pub(super) fn player_card(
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
            let list = egui::ComboBox::from_id_salt("player-kind");
            theme::choice(ui, list, &mut kind, &PlayerKind::ALL, |k| k.name())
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
            let list = egui::ComboBox::from_id_salt("catch-up");
            let ways = [CatchUp::Speed, CatchUp::Jumps, CatchUp::Off];
            theme::choice(ui, list, &mut p.catch_up, &ways, catch_up_text)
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
                            ui.colored_label(RED, e);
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

#[cfg(test)]
mod tests {
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use sppy_client_core::config::SyncParams;

    use super::super::save_blocker;
    use super::*;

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
            save_blocker(&Default::default(), &SyncParams::default(), &h.state().text, "")
                .is_some()
        );

        let mut h = ytdlp();
        let options = h.get_by_role_and_label(Role::TextInput, "Options");
        options.focus();
        options.type_text("--cookies-from-browser firefox");
        h.run();
        assert_eq!(h.state().config.options, ["--cookies-from-browser", "firefox"]);
        assert!(
            save_blocker(&Default::default(), &SyncParams::default(), &h.state().text, "")
                .is_none()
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

    #[test]
    fn languages_split_on_commas_and_spaces() {
        assert_eq!(language_list(" ru, en  ja,,"), ["ru", "en", "ja"]);
        assert!(language_list("  ").is_empty());
    }
}

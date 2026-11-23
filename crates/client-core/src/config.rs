//! Client configuration (`client.toml`, spec §10) and file locations.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sppy_common::config::ServerConfig;
use sppy_player::any::{PlayerKind, PlayerSetup};
use sppy_player::ytdl::YtDlpSetup;
pub use sppy_sync::{
    CatchUp, MAX_SPEED_CORRECTION_RANGE, MIN_SPEED_CORRECTION_RANGE, MsField, Problem, SyncParams,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryMode {
    #[default]
    Stream,
    Preload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedServer {
    pub address: String,
}

/// The player: which one, what it should prefer and how it follows the room, and per
/// program where it is and what it is started with (`[player]`, `[player.mpv]`, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerConfig {
    /// The player in use: `mpv` or `vlc`.
    pub kind: String,
    /// Preferred audio languages, most wanted first (e.g. `["ja"]`).
    pub audio_languages: Vec<String>,
    /// Preferred subtitle languages, most wanted first (e.g. `["ru", "en"]`).
    pub subtitle_languages: Vec<String>,
    /// How this player catches up with the room.
    pub catch_up: CatchUp,
    pub mpv: PlayerProgram,
    pub vlc: PlayerProgram,
    pub ytdlp: YtDlpConfig,
}

/// One player program; each keeps its own, so switching players loses nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerProgram {
    /// Empty = the player's own name, looked up in `PATH` (and for VLC in Program Files).
    pub path: PathBuf,
    pub extra_args: Vec<String>,
}

impl PlayerConfig {
    /// The chosen player; a name this version does not know falls back to mpv.
    pub fn kind(&self) -> PlayerKind {
        PlayerKind::from_id(&self.kind).unwrap_or_default()
    }

    pub fn set_kind(&mut self, kind: PlayerKind) {
        self.kind = kind.id().into();
    }

    /// The program of the chosen player.
    pub fn program(&self) -> &PlayerProgram {
        match self.kind() {
            PlayerKind::Mpv => &self.mpv,
            PlayerKind::Vlc => &self.vlc,
        }
    }

    pub fn program_mut(&mut self) -> &mut PlayerProgram {
        match self.kind() {
            PlayerKind::Mpv => &mut self.mpv,
            PlayerKind::Vlc => &mut self.vlc,
        }
    }
}

impl Default for PlayerConfig {
    fn default() -> Self {
        let program =
            |kind: PlayerKind| PlayerProgram { path: kind.default_path(), extra_args: Vec::new() };
        PlayerConfig {
            kind: PlayerKind::Mpv.id().into(),
            audio_languages: Vec::new(),
            subtitle_languages: Vec::new(),
            catch_up: CatchUp::default(),
            mpv: program(PlayerKind::Mpv),
            vlc: program(PlayerKind::Vlc),
            ytdlp: YtDlpConfig::default(),
        }
    }
}

/// yt-dlp, which finds the video behind a link to a page on a video site; used with either
/// player.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct YtDlpConfig {
    /// The program; empty = let the player find it (`PATH`, and next to mpv).
    pub path: PathBuf,
    /// The tallest video to pick (e.g. 720); none = the best there is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u32>,
    /// More yt-dlp options in their long form, e.g. `--cookies-from-browser firefox`.
    pub options: Vec<String>,
}

impl YtDlpConfig {
    pub fn setup(&self) -> YtDlpSetup {
        YtDlpSetup {
            path: Some(self.path.clone()).filter(|p| !p.as_os_str().is_empty()),
            max_height: self.max_height,
            options: self.options.clone(),
        }
    }
}

const DEFAULT_IDENTIFY_WAIT_MS: u64 = 10_000;

fn is_default_identify_wait(v: &u64) -> bool {
    *v == DEFAULT_IDENTIFY_WAIT_MS
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientConfig {
    pub nickname: String,
    pub mode: DeliveryMode,
    pub prefetch_next: bool,
    /// Old separate list of "my media folders"; moved into `host.media` on load.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub local_media: Vec<PathBuf>,
    /// Sites whose links others add play without asking, besides the well-known video
    /// sites (see [`crate::media::KNOWN_VIDEO_SITES`]).
    pub trusted_sites: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_dir: Option<PathBuf>,
    pub cache_limit_gb: u64,
    pub servers: Vec<SavedServer>,
    pub player: PlayerConfig,
    pub advanced: SyncParams,
    /// Embedded server ("Become host"). Its `media` are "my media folders": local copies
    /// are found there, and they are shared while hosting.
    pub host: ServerConfig,
    /// Host put in invite links: a local IP or the public address (unset = best guess).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invite_host: Option<String>,
    /// Undocumented: how long to wait for an item's fingerprint before downloading or
    /// streaming it (a local copy may turn up); tests shorten it.
    #[doc(hidden)]
    #[serde(skip_serializing_if = "is_default_identify_wait")]
    pub identify_wait_ms: u64,
    /// Undocumented: pauses between download attempts (empty = defaults); tests shorten it.
    #[doc(hidden)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub download_backoff_ms: Vec<u64>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        ClientConfig {
            nickname: String::new(),
            mode: DeliveryMode::Stream,
            prefetch_next: true,
            local_media: Vec::new(),
            trusted_sites: Vec::new(),
            cache_dir: None,
            cache_limit_gb: 20,
            servers: Vec::new(),
            player: PlayerConfig::default(),
            advanced: SyncParams::default(),
            host: ServerConfig::default(),
            invite_host: None,
            identify_wait_ms: DEFAULT_IDENTIFY_WAIT_MS,
            download_backoff_ms: Vec::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot access {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("invalid config {path}: {source}")]
    Parse { path: PathBuf, source: toml::de::Error },
}

impl ClientConfig {
    /// "Reset to defaults" in Settings: the player, yt-dlp, sync, downloads and the address
    /// the embedded server listens on go back to the defaults. The user's own things stay:
    /// name, saved servers, media folders, trusted sites, invite and public addresses, and
    /// what Settings does not show.
    pub fn with_default_settings(&self) -> ClientConfig {
        let d = ClientConfig::default();
        ClientConfig {
            player: d.player,
            advanced: d.advanced,
            prefetch_next: d.prefetch_next,
            cache_limit_gb: d.cache_limit_gb,
            host: ServerConfig { listen: d.host.listen, ..self.host.clone() },
            ..self.clone()
        }
    }

    /// How to start the player: the program and its arguments, and yt-dlp for links.
    pub fn player_setup(&self) -> PlayerSetup {
        let kind = self.player.kind();
        let program = self.player.program();
        let path = if program.path.as_os_str().is_empty() {
            kind.default_path()
        } else {
            program.path.clone()
        };
        PlayerSetup {
            kind,
            path,
            extra_args: program.extra_args.clone(),
            ytdlp: self.player.ytdlp.setup(),
        }
    }

    /// The preferred languages for the player.
    pub fn track_languages(&self) -> sppy_player::TrackLanguages {
        sppy_player::TrackLanguages {
            audio: self.player.audio_languages.clone(),
            subtitles: self.player.subtitle_languages.clone(),
        }
    }

    /// Where downloaded media is kept.
    /// One list of media folders: the old `local_media` joins `host.media`.
    pub fn migrated(mut self) -> Self {
        for path in std::mem::take(&mut self.local_media) {
            if let Ok(root) = sppy_common::folders::new_folder(&self.host.media, &path, None) {
                self.host.media.push(root);
            } else if !self.host.media.iter().any(|r| r.path == path) {
                // Missing right now (e.g. an unplugged disk): keep it anyway.
                let name = sppy_common::folders::default_name(&self.host.media, &path);
                self.host.media.push(sppy_common::config::MediaRoot { name, path });
            }
        }
        self
    }

    /// Folders searched for local copies: "my media folders" and the host's library.
    pub fn media_folders(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        for p in self.local_media.iter().chain(self.host.media.iter().map(|r| &r.path)) {
            if !out.contains(p) {
                out.push(p.clone());
            }
        }
        out
    }

    pub fn media_cache_dir(&self) -> PathBuf {
        self.cache_dir.clone().unwrap_or_else(|| client_paths().cache_dir).join("media")
    }

    /// Load the config; a missing file gives the defaults.
    pub fn load_or_default(path: &Path) -> Result<Self, ConfigError> {
        Self::load_checked(path).map(|(config, _)| config)
    }

    /// Load the config, with sync thresholds that are out of their limits or contradict
    /// each other set back to their defaults; the problems found are returned (and
    /// logged) so the user can be told.
    pub fn load_checked(path: &Path) -> Result<(Self, Vec<Problem>), ConfigError> {
        let mut config = match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str::<toml::Table>(&text)
                .and_then(|mut table| {
                    old_player_layout(&mut table);
                    table.try_into::<Self>()
                })
                .map(Self::migrated)
                .map_err(|source| ConfigError::Parse { path: path.to_owned(), source })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(source) => return Err(ConfigError::Io { path: path.to_owned(), source }),
        };
        let (advanced, problems) = config.advanced.sanitized();
        for p in &problems {
            tracing::warn!("{}: {} The default is used.", path.display(), p.message);
        }
        config.advanced = advanced;
        Ok((config, problems))
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let io = |source| ConfigError::Io { path: path.to_owned(), source };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        // Only what differs from the defaults: changed defaults then reach existing users.
        let mut table = toml::Table::try_from(self).expect("client config always serializes");
        let defaults =
            toml::Table::try_from(Self::default()).expect("client config always serializes");
        strip_defaults(&mut table, &defaults);
        let text = toml::to_string_pretty(&table).expect("a toml table always serializes");
        let tmp = path.with_extension("toml.tmp");
        // Saved links may carry the host token: readable by this user only.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let _ = std::fs::remove_file(&tmp);
        std::io::Write::write_all(&mut options.open(&tmp).map_err(io)?, text.as_bytes())
            .map_err(io)?;
        std::fs::rename(&tmp, path).map_err(io)
    }
}

/// Files from 0.3 and earlier kept the languages and catching up at the top and the player's
/// path and arguments in `[player]` itself; they move to `[player]` and `[player.<kind>]`.
/// Values already in their new place win.
fn old_player_layout(table: &mut toml::Table) {
    let mut player = match table.remove("player") {
        Some(toml::Value::Table(p)) => p,
        None => toml::Table::new(),
        // Not a table: left for the parser to report.
        Some(other) => {
            table.insert("player".into(), other);
            return;
        }
    };
    for key in ["audio_languages", "subtitle_languages", "catch_up"] {
        if let Some(v) = table.remove(key) {
            player.entry(key).or_insert(v);
        }
    }
    let kind = player
        .get("kind")
        .and_then(toml::Value::as_str)
        .and_then(PlayerKind::from_id)
        .unwrap_or_default();
    let mut moved = toml::Table::new();
    for key in ["path", "extra_args"] {
        if let Some(v) = player.remove(key) {
            moved.insert(key.into(), v);
        }
    }
    if !moved.is_empty()
        && let toml::Value::Table(program) =
            player.entry(kind.id()).or_insert_with(|| toml::Value::Table(toml::Table::new()))
    {
        for (k, v) in moved {
            program.entry(k).or_insert(v);
        }
    }
    if !player.is_empty() {
        table.insert("player".into(), toml::Value::Table(player));
    }
}

/// Remove the values equal to `defaults`, descending into tables; emptied tables go too.
fn strip_defaults(table: &mut toml::Table, defaults: &toml::Table) {
    table.retain(|key, value| {
        let Some(default) = defaults.get(key) else { return true };
        if let (toml::Value::Table(t), toml::Value::Table(d)) = (&mut *value, default) {
            strip_defaults(t, d);
            return !t.is_empty();
        }
        value != default
    });
}

/// Where the client keeps its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientPaths {
    pub config_file: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub host_data_dir: PathBuf,
    pub logs_dir: PathBuf,
}

impl ClientPaths {
    /// Everything under one directory (used when `SPPY_HOME` is set, e.g. to run two clients).
    pub fn under(root: &Path) -> Self {
        let data = root.join("data");
        ClientPaths {
            config_file: root.join("config").join("client.toml"),
            cache_dir: root.join(".cache"),
            host_data_dir: data.join("host"),
            logs_dir: data.join("logs"),
            data_dir: data,
        }
    }
}

/// Platform directories for "sppy", or everything under `$SPPY_HOME` when it is set.
pub fn client_paths() -> ClientPaths {
    if let Some(home) = std::env::var_os("SPPY_HOME") {
        return ClientPaths::under(Path::new(&home));
    }
    match directories::ProjectDirs::from("", "", "sppy") {
        Some(d) => ClientPaths {
            config_file: d.config_dir().join("client.toml"),
            data_dir: d.data_dir().to_owned(),
            cache_dir: d.cache_dir().to_owned(),
            host_data_dir: d.data_dir().join("host"),
            logs_dir: d.data_dir().join("logs"),
        },
        None => ClientPaths::under(Path::new(".sppy")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_local_media_joins_the_host_folders() {
        let dir = tempfile::tempdir().unwrap();
        let (movies, extra) = (dir.path().join("Movies"), dir.path().join("Extra"));
        std::fs::create_dir(&movies).unwrap();
        std::fs::create_dir(&extra).unwrap();
        let gone = dir.path().join("Unplugged");
        let text = format!(
            "local_media = [{:?}, {:?}, {:?}]\n[[host.media]]\nname = \"Films\"\npath = {:?}\n",
            movies.display().to_string(),
            extra.display().to_string(),
            gone.display().to_string(),
            movies.display().to_string(),
        );
        let file = dir.path().join("client.toml");
        std::fs::write(&file, text).unwrap();
        let c = ClientConfig::load_or_default(&file).unwrap();
        assert!(c.local_media.is_empty());
        let got: Vec<_> = c.host.media.iter().map(|r| (r.name.as_str(), r.path.clone())).collect();
        assert_eq!(got, [("Films", movies), ("Extra", extra), ("Unplugged", gone)]);
        c.save(&file).unwrap();
        assert!(!std::fs::read_to_string(&file).unwrap().contains("local_media"));
    }

    #[cfg(unix)]
    #[test]
    fn config_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("client.toml");
        std::fs::write(&file, "nickname = \"old\"\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let c = ClientConfig { nickname: "bob".into(), ..ClientConfig::default() };
        c.save(&file).unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "saved links may carry the host token");
    }

    #[test]
    fn only_changed_settings_are_saved() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("client.toml");
        ClientConfig::default().save(&file).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), "");

        let mut c = ClientConfig { nickname: "bob".into(), ..ClientConfig::default() };
        c.advanced.dead_band_ms = 50;
        c.host.listen.set_port(9000);
        c.host.media.push(sppy_common::config::MediaRoot { name: "M".into(), path: "/m".into() });
        c.save(&file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        for wanted in ["nickname", "dead_band_ms", "listen", "[[host.media]]"] {
            assert!(text.contains(wanted), "{wanted} missing in:\n{text}");
        }
        for unwanted in ["cache_limit_gb", "prefetch_next", "seek_threshold_ms", "max_participants"]
        {
            assert!(!text.contains(unwanted), "{unwanted} saved in:\n{text}");
        }
        assert_eq!(ClientConfig::load_or_default(&file).unwrap(), c);
    }

    #[test]
    fn each_player_keeps_its_own_program_and_arguments() {
        let mut p = PlayerConfig {
            mpv: PlayerProgram {
                path: "/opt/mpv/mpv".into(),
                extra_args: vec!["--volume=70".into()],
            },
            ..PlayerConfig::default()
        };
        p.set_kind(PlayerKind::Vlc);
        let c = ClientConfig { player: p.clone(), ..ClientConfig::default() };
        let setup = c.player_setup();
        assert_eq!(
            (setup.kind, setup.path, setup.extra_args),
            (PlayerKind::Vlc, "vlc".into(), vec![])
        );
        p.set_kind(PlayerKind::Mpv);
        assert_eq!(p.program().path, PathBuf::from("/opt/mpv/mpv"), "kept while VLC was used");
        assert_eq!(p.program().extra_args, ["--volume=70"]);
        let unknown = PlayerConfig { kind: "mplayer".into(), ..PlayerConfig::default() };
        assert_eq!(unknown.kind(), PlayerKind::Mpv);
    }

    /// Files written by 0.3 and earlier: languages and catching up at the top, the
    /// player's path and arguments in [player] itself.
    #[test]
    fn an_old_file_is_read_into_the_player_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.toml");
        std::fs::write(
            &path,
            "nickname = \"bob\"\naudio_languages = [\"ja\"]\nsubtitle_languages = [\"ru\"]\n\
             catch_up = \"jumps\"\n[player]\nkind = \"vlc\"\npath = \"/opt/vlc\"\n\
             extra_args = [\"--no-osd\"]\n",
        )
        .unwrap();
        let c = ClientConfig::load_or_default(&path).unwrap();
        assert_eq!(c.nickname, "bob");
        assert_eq!(c.player.kind(), PlayerKind::Vlc);
        assert_eq!(c.player.audio_languages, ["ja"]);
        assert_eq!(c.player.subtitle_languages, ["ru"]);
        assert_eq!(c.player.catch_up, CatchUp::Jumps);
        assert_eq!(c.player.vlc.path, PathBuf::from("/opt/vlc"));
        assert_eq!(c.player.vlc.extra_args, ["--no-osd"]);
        assert_eq!(c.player.mpv, PlayerConfig::default().mpv, "mpv untouched");

        c.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let table: toml::Table = toml::from_str(&text).unwrap();
        for old in ["audio_languages", "subtitle_languages", "catch_up"] {
            assert!(!table.contains_key(old), "{old} left at the top:\n{text}");
        }
        let player = table["player"].as_table().unwrap();
        assert_eq!(player["audio_languages"].as_array().unwrap().len(), 1, "{text}");
        assert!(!player.contains_key("path"), "{text}");
        assert_eq!(player["vlc"]["path"].as_str(), Some("/opt/vlc"), "{text}");
        assert_eq!(ClientConfig::load_or_default(&path).unwrap(), c);
    }

    #[test]
    fn a_player_section_without_a_path_uses_the_players_name() {
        let c: ClientConfig =
            toml::from_str("[player]\nkind = \"vlc\"\n[player.vlc]\nextra_args = [\"--no-osd\"]\n")
                .unwrap();
        let setup = c.player_setup();
        assert_eq!(setup.path, PathBuf::from("vlc"));
        assert_eq!(setup.extra_args, ["--no-osd"]);
    }

    /// Reset in Settings: what the app does goes back to the defaults; what the user has
    /// (name, servers, folders, trusted sites, addresses) stays.
    #[test]
    fn reset_keeps_the_users_things() {
        let mut c = ClientConfig {
            nickname: "bob".into(),
            mode: DeliveryMode::Preload,
            trusted_sites: vec!["example.org".into()],
            servers: vec![SavedServer { address: "sppy://h:1/t".into() }],
            invite_host: Some("10.0.0.2".into()),
            prefetch_next: false,
            cache_limit_gb: 3,
            ..ClientConfig::default()
        };
        c.player.set_kind(PlayerKind::Vlc);
        c.player.audio_languages = vec!["ja".into()];
        c.player.vlc.extra_args = vec!["--no-osd".into()];
        c.player.ytdlp.max_height = Some(480);
        c.advanced.dead_band_ms = 400;
        c.host.listen = "127.0.0.1:9000".parse().unwrap();
        c.host.public_address = Some("box.example".into());
        c.host.media.push(sppy_common::config::MediaRoot { name: "M".into(), path: "/m".into() });

        let r = c.with_default_settings();
        let d = ClientConfig::default();
        assert_eq!(r.player, d.player);
        assert_eq!(r.advanced, d.advanced);
        assert_eq!((r.prefetch_next, r.cache_limit_gb), (d.prefetch_next, d.cache_limit_gb));
        assert_eq!(r.host.listen, d.host.listen);
        assert_eq!(r.nickname, "bob");
        assert_eq!(r.mode, DeliveryMode::Preload);
        assert_eq!(r.trusted_sites, c.trusted_sites);
        assert_eq!(r.servers, c.servers);
        assert_eq!(r.invite_host, c.invite_host);
        assert_eq!(r.host.public_address, c.host.public_address);
        assert_eq!(r.host.media, c.host.media);
    }

    #[test]
    fn config_defaults() {
        let c = ClientConfig::default();
        assert_eq!(c.mode, DeliveryMode::Stream);
        assert!(c.prefetch_next);
        assert_eq!(c.cache_limit_gb, 20);
        assert_eq!(c.player.kind, "mpv");
        assert_eq!(c.player.mpv.path, std::path::PathBuf::from("mpv"));
        assert_eq!(c.player.vlc.path, std::path::PathBuf::from("vlc"));
        assert_eq!(c.advanced, sppy_sync::SyncParams::default());
        assert_eq!(c.host, sppy_common::config::ServerConfig::default());
    }

    #[test]
    fn config_roundtrip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/client.toml");
        assert_eq!(ClientConfig::load_or_default(&path).unwrap(), ClientConfig::default());
        let mut c = ClientConfig {
            nickname: "alice".into(),
            mode: DeliveryMode::Preload,
            ..ClientConfig::default()
        };
        c.servers.push(SavedServer { address: "sppy://h:1/t".into() });
        c.advanced.dead_band_ms = 120;
        c.host.media.push(sppy_common::config::MediaRoot { name: "M".into(), path: "/m".into() });
        c.save(&path).unwrap();
        assert_eq!(ClientConfig::load_or_default(&path).unwrap(), c);
    }

    #[test]
    fn yt_dlp_settings_reach_the_player_and_survive_a_save() {
        let c: ClientConfig = toml::from_str("nickname = \"bob\"\n").unwrap();
        assert_eq!(c.player_setup().ytdlp, YtDlpSetup::default(), "older files have none");
        let toml = "[player.ytdlp]\npath = \"/opt/yt-dlp\"\nmax_height = 720\n\
                    options = [\"--cookies-from-browser\", \"firefox\"]\n";
        let c: ClientConfig = toml::from_str(toml).unwrap();
        let setup = c.player_setup().ytdlp;
        assert_eq!(setup.path, Some(PathBuf::from("/opt/yt-dlp")));
        assert_eq!(setup.max_height, Some(720));
        assert_eq!(setup.options, ["--cookies-from-browser", "firefox"]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.toml");
        c.save(&path).unwrap();
        assert_eq!(ClientConfig::load_or_default(&path).unwrap(), c);
        let mut blank = ClientConfig::default();
        blank.player.ytdlp.path = PathBuf::new();
        assert_eq!(blank.player_setup().ytdlp.path, None, "an empty path means: find it");
    }

    #[test]
    fn partial_file_uses_defaults() {
        let c: ClientConfig = toml::from_str(
            "nickname = \"bob\"\nmode = \"preload\"\n[advanced]\nseek_threshold_ms = 2000\n",
        )
        .unwrap();
        assert_eq!(c.nickname, "bob");
        assert_eq!(c.mode, DeliveryMode::Preload);
        assert_eq!(c.advanced.seek_threshold_ms, 2000);
        assert_eq!(c.advanced.dead_band_ms, 100);
        assert_eq!(c.cache_limit_gb, 20);
    }

    #[test]
    fn invalid_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.toml");
        std::fs::write(&path, "cache_limit_gb = \"lots\"").unwrap();
        assert!(ClientConfig::load_or_default(&path).is_err());
    }

    #[test]
    fn bad_sync_thresholds_fall_back_to_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.toml");
        std::fs::write(
            &path,
            "nickname = \"bob\"\n[advanced]\nsettle_ms = 600000\nhorizon_ms = 20000\n\
             speed_exit_ms = 500\n",
        )
        .unwrap();
        let (c, problems) = ClientConfig::load_checked(&path).unwrap();
        assert_eq!(c.nickname, "bob");
        assert_eq!(
            c.advanced,
            SyncParams { horizon_ms: 20_000, ..SyncParams::default() },
            "only the bad values are replaced"
        );
        let messages: Vec<&str> = problems.iter().map(|p| p.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "Settle time must be at most 10000 ms.",
                "Speed correction exit must be below the dead band."
            ]
        );
        assert_eq!(ClientConfig::load_or_default(&path).unwrap(), c);
    }

    #[test]
    fn paths_under_sppy_home() {
        let p = ClientPaths::under(std::path::Path::new("/x"));
        assert_eq!(p.config_file, std::path::PathBuf::from("/x/config/client.toml"));
        assert_eq!(p.cache_dir, std::path::PathBuf::from("/x/.cache"));
        assert_eq!(p.host_data_dir, std::path::PathBuf::from("/x/data/host"));
        assert_eq!(p.logs_dir, std::path::PathBuf::from("/x/data/logs"));
    }
}

//! `Player` implementation for mpv (spec §8.2).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::ipc::{IpcPath, MpvIpc, new_ipc_path, reply};
use super::wire::MpvIncoming;
use crate::ytdl::YtDlpSetup;
use crate::{
    Capabilities, MediaSource, Player, PlayerError, PlayerEvent, PlayerLauncher, PlayerResult,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

const OBSERVED: &[&str] = &[
    "time-pos",
    "pause",
    "speed",
    "eof-reached",
    "paused-for-cache",
    "demuxer-cache-duration",
    "demuxer-cache-state",
];

#[derive(Debug, Clone)]
pub struct MpvConfig {
    pub path: PathBuf,
    pub extra_args: Vec<String>,
    /// No window, no audio, no user config (tests).
    pub headless: bool,
    /// The user's yt-dlp settings, for the links mpv opens with its ytdl_hook.
    pub ytdlp: YtDlpSetup,
}

impl Default for MpvConfig {
    fn default() -> Self {
        MpvConfig {
            path: PathBuf::from("mpv"),
            extra_args: Vec::new(),
            headless: false,
            ytdlp: YtDlpSetup::default(),
        }
    }
}

impl MpvConfig {
    fn args(&self, ipc: &IpcPath) -> Vec<String> {
        let mut args: Vec<String> = [
            "--idle=yes",
            "--keep-open=yes",
            // Without this mpv pauses at the end, which would look like a user pause.
            "--keep-open-pause=no",
            "--pause",
            "--hr-seek=yes",
            "--audio-pitch-correction=yes",
            "--title=sppy",
            "--no-terminal",
        ]
        .map(String::from)
        .to_vec();
        args.push(format!("--input-ipc-server={}", ipc.as_arg()));
        if self.headless {
            args.extend(["--vo=null", "--ao=null", "--no-config"].map(String::from));
        } else {
            args.push("--force-window=yes".into());
        }
        args.extend(crate::ytdl::mpv_args(&self.ytdlp));
        // Last, so that the user's own arguments win.
        args.extend(self.extra_args.iter().cloned());
        args
    }
}

/// Launches mpv processes. Clones share the configuration, so the app can change the mpv path
/// or arguments for the next launch (see [`MpvLauncher::set_config`]).
#[derive(Debug, Clone, Default)]
pub struct MpvLauncher {
    cfg: Arc<Mutex<MpvConfig>>,
}

impl MpvLauncher {
    pub fn new(cfg: MpvConfig) -> Self {
        MpvLauncher { cfg: Arc::new(Mutex::new(cfg)) }
    }

    pub fn set_config(&self, cfg: MpvConfig) {
        *self.cfg.lock().expect("mpv config") = cfg;
    }
}

impl PlayerLauncher for MpvLauncher {
    type P = MpvPlayer;

    async fn launch(&self) -> PlayerResult<MpvPlayer> {
        let cfg = self.cfg.lock().expect("mpv config").clone();
        MpvPlayer::launch(&cfg).await
    }
}

/// The load asked for last. mpv goes on telling of the item before for a while, and that
/// must not be taken for the new one's: its playlist entry has a lower number.
#[derive(Debug, Default)]
struct Loading {
    /// Subtitles to add once the item is open.
    subs: Vec<String>,
    /// The lowest entry that can be of this load.
    first_entry: u64,
    /// The highest entry heard of.
    last_entry: u64,
    /// The entry of this load that could not be opened. Those after it are the rest of a
    /// list, which mpv goes on to by itself.
    failed_entry: Option<u64>,
    /// The subtitle mpv is fetching for the item.
    adding: Option<String>,
    /// Those it was still fetching when their item was replaced.
    interrupted: Vec<String>,
}

impl Loading {
    /// Whether what mpv tells of `entry` is of no interest any more.
    fn is_past(&self, entry: Option<u64>) -> bool {
        entry.is_some_and(|e| e < self.first_entry || self.failed_entry.is_some_and(|f| e > f))
    }
}

/// An event and, if it is about opening an item, its playlist entry.
type ItemEvent = (Option<u64>, PlayerEvent);

pub struct MpvPlayer {
    ipc: Arc<MpvIpc>,
    events: mpsc::UnboundedReceiver<ItemEvent>,
    loading: Arc<Mutex<Loading>>,
    /// Held while mpv is told to load or to stop: a stop meant for an item that failed must
    /// not end the next one.
    turn: Arc<tokio::sync::Mutex<()>>,
    kill: Option<oneshot::Sender<()>>,
    /// Temporary UTF-8 symlinks for non-UTF-8 paths of the current item.
    links: Vec<PathBuf>,
    ipc_path: IpcPath,
    /// mpv before 0.38 takes a file's options right after the flags, without an index.
    old_loadfile: bool,
}

/// mpv's JSON IPC only carries UTF-8. A path that is not valid UTF-8 is opened through a
/// UTF-8-named symlink next to the IPC sockets (Unix); the link is kept until the next load.
fn source_arg(src: &MediaSource, links: &mut Vec<PathBuf>) -> PlayerResult<String> {
    match src {
        // mpv runs yt-dlp for links by itself (ytdl_hook).
        MediaSource::Url(u) | MediaSource::Link(u) => Ok(u.clone()),
        MediaSource::Path(p) => match p.to_str() {
            Some(s) => Ok(s.to_owned()),
            None => utf8_alias(p, links),
        },
    }
}

#[cfg(unix)]
fn utf8_alias(path: &std::path::Path, links: &mut Vec<PathBuf>) -> PlayerResult<String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("bin");
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = format!("sppy-media-{}-{n}.{ext}", std::process::id());
    let link = super::ipc::socket_dir().join(name);
    std::os::unix::fs::symlink(path, &link)
        .map_err(|e| PlayerError::Ipc(format!("cannot alias {}: {e}", path.display())))?;
    links.push(link.clone());
    Ok(link.to_string_lossy().into_owned())
}

#[cfg(not(unix))]
fn utf8_alias(path: &std::path::Path, _links: &mut Vec<PathBuf>) -> PlayerResult<String> {
    Err(PlayerError::Ipc(format!("path is not valid Unicode: {}", path.display())))
}

fn remove_links(links: &mut Vec<PathBuf>) {
    for l in links.drain(..) {
        let _ = std::fs::remove_file(l);
    }
}

fn secs_to_ms(v: &Value) -> Option<u64> {
    v.as_f64().filter(|s| s.is_finite() && *s >= 0.0).map(|s| (s * 1000.0).round() as u64)
}

/// Why mpv closed as soon as it was started. The player says nothing (`--no-terminal`), so
/// mpv is asked again: it checks its arguments before it gets to `--version`.
async fn why_closed(cfg: &MpvConfig) -> String {
    const CLOSED: &str = "mpv closed as soon as it was started";
    let asked = tokio::process::Command::new(&cfg.path)
        .args(crate::ytdl::mpv_args(&cfg.ytdlp))
        .args(&cfg.extra_args)
        .arg("--version")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let said = match tokio::time::timeout(Duration::from_secs(3), asked).await {
        Ok(Ok(output)) if !output.status.success() => [output.stdout, output.stderr].concat(),
        _ => return CLOSED.into(),
    };
    let said = String::from_utf8_lossy(&said);
    match said.lines().map(str::trim).find(|line| line.starts_with("Error parsing")) {
        Some(line) => format!("{CLOSED}: {line}. See Extra arguments in Settings"),
        None => CLOSED.into(),
    }
}

impl MpvPlayer {
    async fn launch(cfg: &MpvConfig) -> PlayerResult<MpvPlayer> {
        #[cfg(unix)]
        {
            super::ipc::cleanup_stale_sockets(&super::ipc::socket_dir());
            super::ipc::cleanup_stale_sockets(&std::env::temp_dir());
        }
        let ipc_path = new_ipc_path();
        let mut child = tokio::process::Command::new(&cfg.path)
            .args(cfg.args(&ipc_path))
            .envs(crate::proxy::exception())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    PlayerError::NotInstalled {
                        player: "mpv",
                        path: cfg.path.display().to_string(),
                    }
                } else {
                    PlayerError::Launch(format!("{}: {e}", cfg.path.display()))
                }
            })?;
        let connected = tokio::select! {
            connected = MpvIpc::connect(&ipc_path, CONNECT_TIMEOUT) => connected,
            // Over an argument it does not know mpv closes before there is anything to
            // connect to.
            _ = child.wait() => return Err(PlayerError::Launch(why_closed(cfg).await)),
        };
        let (ipc, raw_events) = match connected {
            Ok(x) => x,
            Err(e) => {
                let _ = child.kill().await;
                return Err(PlayerError::Launch(e.to_string()));
            }
        };
        let ipc = Arc::new(ipc);
        for (id, name) in OBSERVED.iter().enumerate() {
            ipc.command(vec![json!("observe_property"), json!(id + 1), json!(name)]).await?;
        }
        // Why a link fails is only in the log of mpv's ytdl_hook.
        ipc.command(vec![json!("request_log_messages"), json!("warn")]).await?;

        let (tx, events) = mpsc::unbounded_channel();
        let loading: Arc<Mutex<Loading>> = Arc::default();
        let turn: Arc<tokio::sync::Mutex<()>> = Arc::default();
        tokio::spawn(pump(ipc.clone(), raw_events, tx.clone(), loading.clone(), turn.clone()));

        let path_for_player = ipc_path.clone();
        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let code = tokio::select! {
                status = child.wait() => status.ok().and_then(|s| s.code()),
                _ = kill_rx => {
                    let _ = child.kill().await;
                    None
                }
            };
            let _ = tx.send((None, PlayerEvent::Exited { code }));
            #[cfg(unix)]
            {
                let IpcPath::Socket(p) = &ipc_path;
                let _ = std::fs::remove_file(p);
            }
        });
        Ok(MpvPlayer {
            ipc,
            events,
            loading,
            turn,
            kill: Some(kill_tx),
            links: Vec::new(),
            ipc_path: path_for_player,
            old_loadfile: false,
        })
    }

    /// Where this player's IPC socket / pipe lives.
    pub fn ipc_path(&self) -> &IpcPath {
        &self.ipc_path
    }

    /// Read an mpv property (diagnostics and tests).
    pub async fn get_property(&self, name: &str) -> PlayerResult<Value> {
        self.ipc.command(vec![json!("get_property"), json!(name)]).await
    }

    /// Ask mpv to quit (exit code 0).
    pub async fn quit(&self) {
        let _ = self.ipc.command(vec![json!("quit"), json!(0)]).await;
    }

    async fn loadfile(&self, args: Vec<Value>) -> PlayerResult {
        let command = std::iter::once(json!("loadfile")).chain(args).collect();
        let reply = self.ipc.command(command).await?;
        if let Some(entry) = reply.get("playlist_entry_id").and_then(Value::as_u64) {
            let mut loading = self.loading.lock().expect("loading");
            loading.first_entry = entry;
            loading.last_entry = loading.last_entry.max(entry);
        }
        Ok(())
    }

    async fn cmd(&self, args: Vec<Value>) -> PlayerResult {
        self.ipc.command(args).await.map(|_| ())
    }
}

impl Drop for MpvPlayer {
    fn drop(&mut self) {
        if let Some(kill) = self.kill.take() {
            let _ = kill.send(());
        }
        remove_links(&mut self.links);
        // A killed mpv cannot remove its own socket.
        #[cfg(unix)]
        {
            let IpcPath::Socket(p) = &self.ipc_path;
            let _ = std::fs::remove_file(p);
        }
    }
}

/// The per-file option that keeps mpv's ytdl_hook off a URL.
const NO_YTDL: &str = "ytdl=no";

/// How long a failed load waits for the reason mpv's ytdl_hook logs.
const LOG_GRACE: Duration = Duration::from_millis(500);

/// Why the file failed to load. mpv hands out the events it has queued before the log lines
/// it holds, so under load the end of the file comes before the ytdl_hook's verdict: wait a
/// little for it. Other messages that come meanwhile go to `deferred`, in order.
async fn failure_reason(
    raw: &mut mpsc::UnboundedReceiver<MpvIncoming>,
    deferred: &mut VecDeque<MpvIncoming>,
    ytdl_log: &mut String,
) -> String {
    let deadline = tokio::time::Instant::now() + LOG_GRACE;
    loop {
        if let Some(reason) = crate::ytdl::mpv_failure(ytdl_log) {
            return reason;
        }
        match tokio::time::timeout_at(deadline, raw.recv()).await {
            Ok(Some(MpvIncoming::Log { prefix, text })) => {
                if prefix == "ytdl_hook" {
                    ytdl_log.push_str(&text);
                }
            }
            Ok(Some(other)) => deferred.push_back(other),
            Ok(None) | Err(_) => return "mpv could not open the media".into(),
        }
    }
}

/// `entry` could not be opened. If it was the first of a list, mpv goes on to the next one,
/// but what comes after an item is up to the room.
async fn stop_after_failure(
    ipc: &MpvIpc,
    loading: &Mutex<Loading>,
    turn: &tokio::sync::Mutex<()>,
    entry: Option<u64>,
) {
    let _turn = turn.lock().await;
    {
        let mut loading = loading.lock().expect("loading");
        // Another item was asked for meanwhile, and that has replaced the list.
        if loading.is_past(entry) {
            return;
        }
        loading.failed_entry = entry;
    }
    if let Err(e) = ipc.command(vec![json!("stop")]).await {
        tracing::warn!("cannot stop mpv after a failed load: {e}");
    }
}

/// A subtitle that comes just as its item is replaced ends up with the next one: mpv is told
/// to drop those of `interrupted` it has.
async fn drop_strays(ipc: &MpvIpc, interrupted: &[String]) -> PlayerResult {
    let tracks = ipc.command(vec![json!("get_property"), json!("track-list")]).await?;
    for track in tracks.as_array().into_iter().flatten() {
        let file = track["external-filename"].as_str();
        if track["type"] == "sub" && file.is_some_and(|f| interrupted.iter().any(|i| i == f)) {
            ipc.command(vec![json!("sub-remove"), track["id"].clone()]).await?;
        }
    }
    Ok(())
}

/// Add the subtitles of `entry`, one after another so that they stay in order. The first one
/// (the caller orders them by preference) is shown right away; the others are only added as
/// tracks.
async fn add_subtitles(
    ipc: Arc<MpvIpc>,
    loading: Arc<Mutex<Loading>>,
    turn: Arc<tokio::sync::Mutex<()>>,
    entry: Option<u64>,
    subs: Vec<String>,
) {
    for (i, sub) in subs.into_iter().enumerate() {
        let sent = {
            // mpv adds a subtitle to whatever it has open, so no load may come in between;
            // one that comes later ends what is still being fetched.
            let _turn = turn.lock().await;
            {
                let mut loading = loading.lock().expect("loading");
                if loading.is_past(entry) {
                    return;
                }
                loading.adding = Some(sub.clone());
            }
            // Never "select" here: mpv 0.42 can hang for good when it selects a subtitle
            // that comes just as the item is replaced.
            ipc.command_in_background(vec![json!("sub-add"), json!(sub), json!("auto")]).await
        };
        let mut added = match sent {
            Ok(pending) => reply(pending).await,
            Err(e) => Err(e),
        };
        let _turn = turn.lock().await;
        {
            let mut loading = loading.lock().expect("loading");
            if loading.is_past(entry) {
                return;
            }
            loading.adding = None;
        }
        if i == 0 && added.is_ok() {
            // Selects the one that is there: nothing is fetched again.
            added = ipc.command(vec![json!("sub-add"), json!(sub), json!("cached")]).await;
        }
        match added {
            Ok(_) => {}
            Err(PlayerError::Gone) => return,
            Err(e) => tracing::warn!("cannot add subtitle {sub}: {e}"),
        }
    }
}

/// Translate raw mpv events into `PlayerEvent`s.
async fn pump(
    ipc: Arc<MpvIpc>,
    mut raw: mpsc::UnboundedReceiver<MpvIncoming>,
    tx: mpsc::UnboundedSender<ItemEvent>,
    loading: Arc<Mutex<Loading>>,
    turn: Arc<tokio::sync::Mutex<()>>,
) {
    let is_past = |entry| loading.lock().expect("loading").is_past(entry);
    // The playlist entry mpv is opening or has open.
    let mut current = None;
    let mut seeking = false;
    let mut cache_ms = 0u64;
    let mut cache_eof = false;
    // What ytdl_hook logged since the current file started loading.
    let mut ytdl_log = String::new();
    // Messages that came while a failed load waited for its reason.
    let mut deferred = VecDeque::new();
    loop {
        let msg = match deferred.pop_front() {
            Some(msg) => msg,
            None => match raw.recv().await {
                Some(msg) => msg,
                None => return,
            },
        };
        let (event, name, data, reason, entry) = match msg {
            MpvIncoming::Event { event, name, data, reason, entry } => {
                (event, name, data, reason, entry)
            }
            MpvIncoming::Log { prefix, text } => {
                if prefix == "ytdl_hook" {
                    ytdl_log.push_str(&text);
                }
                continue;
            }
            MpvIncoming::Reply { .. } => continue,
        };
        let out = match event.as_str() {
            "property-change" => match (name.as_deref().unwrap_or(""), data.unwrap_or(Value::Null))
            {
                ("time-pos", v) => secs_to_ms(&v).map(PlayerEvent::TimePos),
                ("pause", Value::Bool(true)) => {
                    // The frame it stopped on, which a report of the last frame shown may
                    // not be: the position comes first (see `PlayerEvent::Pause`).
                    let pos = ipc.command(vec![json!("get_property"), json!("time-pos")]).await;
                    if let Some(ms) = pos.ok().and_then(|v| secs_to_ms(&v)) {
                        let _ = tx.send((None, PlayerEvent::TimePos(ms)));
                    }
                    Some(PlayerEvent::Pause(true))
                }
                ("pause", Value::Bool(b)) => Some(PlayerEvent::Pause(b)),
                ("speed", v) => v.as_f64().map(PlayerEvent::Speed),
                ("eof-reached", Value::Bool(true)) => Some(PlayerEvent::Eof),
                ("paused-for-cache", Value::Bool(b)) => Some(PlayerEvent::Buffering(b)),
                ("demuxer-cache-duration", v) => {
                    cache_ms = secs_to_ms(&v).unwrap_or(0);
                    Some(PlayerEvent::CacheAhead { ms: cache_ms, eof: cache_eof })
                }
                ("demuxer-cache-state", v) => {
                    let eof = v.get("eof").and_then(Value::as_bool).unwrap_or(false);
                    if eof != cache_eof {
                        cache_eof = eof;
                        Some(PlayerEvent::CacheAhead { ms: cache_ms, eof })
                    } else {
                        None
                    }
                }
                _ => None,
            },
            "seek" => {
                seeking = true;
                None
            }
            "playback-restart" if seeking => {
                seeking = false;
                let pos = ipc.command(vec![json!("get_property"), json!("time-pos")]).await;
                pos.ok()
                    .and_then(|v| secs_to_ms(&v))
                    .map(|position_ms| PlayerEvent::Seeked { position_ms })
            }
            "file-loaded" if is_past(current) => None,
            "file-loaded" => {
                // What was opened may be a list, of which this is the first item: what comes
                // after it is up to the room. Clearing leaves the item that is open.
                if let Err(e) = ipc.command(vec![json!("playlist-clear")]).await {
                    tracing::warn!("cannot clear mpv's playlist: {e}");
                }
                let duration = ipc.command(vec![json!("get_property"), json!("duration")]).await;
                let title = ipc.command(vec![json!("get_property"), json!("media-title")]).await;
                let (subs, interrupted) = {
                    let mut loading = loading.lock().expect("loading");
                    match loading.is_past(current) {
                        true => Default::default(),
                        false => (
                            std::mem::take(&mut loading.subs),
                            std::mem::take(&mut loading.interrupted),
                        ),
                    }
                };
                if !interrupted.is_empty()
                    && let Err(e) = drop_strays(&ipc, &interrupted).await
                {
                    tracing::warn!("cannot remove the subtitles of the item before: {e}");
                }
                // The server may take its time to send them: nothing waits for that.
                if !subs.is_empty() {
                    let (ipc, loading, turn) = (ipc.clone(), loading.clone(), turn.clone());
                    tokio::spawn(add_subtitles(ipc, loading, turn, current, subs));
                }
                Some(PlayerEvent::FileLoaded {
                    duration_ms: duration.ok().and_then(|v| secs_to_ms(&v)),
                    title: title.ok().and_then(|v| v.as_str().map(str::to_owned)),
                })
            }
            "start-file" => {
                current = entry;
                if let Some(e) = entry {
                    let mut loading = loading.lock().expect("loading");
                    loading.last_entry = loading.last_entry.max(e);
                }
                ytdl_log.clear();
                // A seek under way in the previous file ends with it: the new file's
                // playback-restart is no seek, but its start.
                seeking = false;
                None
            }
            "end-file" if reason.as_deref() == Some("error") && !is_past(entry) => {
                stop_after_failure(&ipc, &loading, &turn, entry).await;
                let message = failure_reason(&mut raw, &mut deferred, &mut ytdl_log).await;
                Some(PlayerEvent::LoadFailed { message })
            }
            _ => None,
        };
        let entry = match &out {
            Some(PlayerEvent::FileLoaded { .. }) => current,
            Some(PlayerEvent::LoadFailed { .. }) => entry,
            _ => None,
        };
        if let Some(ev) = out
            && tx.send((entry, ev)).is_err()
        {
            return;
        }
    }
}

impl Player for MpvPlayer {
    fn capabilities(&self) -> Capabilities {
        Capabilities { speed: true, sub_add: true, osd: true, cache_ahead: true }
    }

    async fn load(&mut self, media: MediaSource, subtitles: Vec<MediaSource>) -> PlayerResult {
        remove_links(&mut self.links);
        let mut links = Vec::new();
        let subs = subtitles
            .iter()
            .map(|s| source_arg(s, &mut links))
            .collect::<PlayerResult<Vec<_>>>()?;
        let src = source_arg(&media, &mut links)?;
        self.links = links;
        let turn = self.turn.clone();
        let _turn = turn.lock().await;
        {
            let mut loading = self.loading.lock().expect("loading");
            loading.subs = subs;
            loading.first_entry = loading.last_entry + 1;
            loading.failed_entry = None;
            let interrupted = loading.adding.take();
            loading.interrupted.extend(interrupted);
        }
        // mpv runs yt-dlp on every http URL; the server's own files need none, and a
        // file the server cannot give would fail behind yt-dlp's message.
        if matches!(media, MediaSource::Link(_)) {
            return self.loadfile(vec![json!(src), json!("replace")]).await;
        }
        if !self.old_loadfile {
            let new = vec![json!(src), json!("replace"), json!(-1), json!(NO_YTDL)];
            match self.loadfile(new).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    tracing::debug!("loadfile with an index refused ({e}): mpv before 0.38");
                    self.old_loadfile = true;
                }
            }
        }
        self.loadfile(vec![json!(src), json!("replace"), json!(NO_YTDL)]).await
    }

    async fn set_track_languages(&mut self, languages: &crate::TrackLanguages) -> PlayerResult {
        let alang = crate::languages::language_codes(&languages.audio);
        self.cmd(vec![json!("set_property"), json!("alang"), json!(alang)]).await?;
        let slang = crate::languages::language_codes(&languages.subtitles);
        self.cmd(vec![json!("set_property"), json!("slang"), json!(slang)]).await
    }

    async fn play(&mut self) -> PlayerResult {
        self.cmd(vec![json!("set_property"), json!("pause"), json!(false)]).await
    }

    async fn pause(&mut self) -> PlayerResult {
        self.cmd(vec![json!("set_property"), json!("pause"), json!(true)]).await
    }

    async fn seek(&mut self, position_ms: u64) -> PlayerResult {
        let secs = position_ms as f64 / 1000.0;
        self.cmd(vec![json!("seek"), json!(secs), json!("absolute+exact")]).await
    }

    async fn set_speed(&mut self, speed: f64) -> PlayerResult {
        self.cmd(vec![json!("set_property"), json!("speed"), json!(speed)]).await
    }

    async fn osd(&mut self, text: &str, duration_ms: u64) -> PlayerResult {
        self.cmd(osd_command(text, duration_ms)).await
    }

    async fn next_event(&mut self) -> Option<PlayerEvent> {
        loop {
            let (entry, event) = self.events.recv().await?;
            if !self.loading.lock().expect("loading").is_past(entry) {
                return Some(event);
            }
        }
    }
}

/// `show-text` of `text` as it is. The texts come from others (chat, nicknames, titles):
/// mpv would expand `${path}` in them (the media URL, local paths) and `${osd-ass-cc/0}`
/// would turn on ASS markup; `$>` turns expansion off for the rest of the string.
fn osd_command(text: &str, duration_ms: u64) -> Vec<Value> {
    vec![json!("show-text"), json!(format!("$>{text}")), json!(duration_ms)]
}

#[cfg(test)]
mod osd_tests {
    use super::*;

    /// What mpv makes of the text `osd` shows: the text itself, nothing expanded.
    #[tokio::test]
    async fn osd_text_is_shown_without_property_expansion() {
        let available = std::process::Command::new("mpv")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !available {
            eprintln!("mpv not found, skipping");
            return;
        }
        let cfg = MpvConfig { headless: true, ..MpvConfig::default() };
        let p = MpvPlayer::launch(&cfg).await.expect("launch mpv");
        for text in ["${path} ${mpv-version}", "${osd-ass-cc/0}{\\an5}fake", "$$ $> 100%"] {
            let shown = osd_command(text, 1000).remove(1);
            let expanded = p.ipc.command(vec![json!("expand-text"), shown]).await.unwrap();
            assert_eq!(expanded, json!(text));
        }
        p.quit().await;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::ffi::OsStrExt;

    use super::*;

    /// The user's own mpv arguments come after the yt-dlp ones, so they win.
    #[test]
    fn ytdlp_settings_go_before_the_users_arguments() {
        let cfg = MpvConfig {
            extra_args: vec!["--ytdl-format=worst".into()],
            ytdlp: YtDlpSetup { max_height: Some(480), ..YtDlpSetup::default() },
            ..MpvConfig::default()
        };
        let args = cfg.args(&new_ipc_path());
        let ours = args.iter().position(|a| a.starts_with("--ytdl-format=bestvideo")).unwrap();
        let theirs = args.iter().position(|a| a == "--ytdl-format=worst").unwrap();
        assert!(ours < theirs, "{args:?}");
    }

    /// The link shows where the file is, so it goes to the per-user runtime dir (where the
    /// IPC sockets are), not to the temp dir every local user can list.
    #[test]
    fn non_utf8_path_is_aliased_in_the_private_dir() {
        let dir = tempfile::tempdir().unwrap();
        let name = std::ffi::OsStr::from_bytes(b"caf\xe9.mkv");
        let file = dir.path().join(name);
        std::fs::write(&file, b"x").unwrap();
        let mut links = Vec::new();
        let arg = source_arg(&MediaSource::Path(file.clone()), &mut links).unwrap();
        let link = PathBuf::from(&arg);
        assert_eq!(link.parent(), Some(super::super::ipc::socket_dir().as_path()));
        assert_eq!(std::fs::read_link(&link).unwrap(), file);
        assert!(arg.ends_with(".mkv"));
        remove_links(&mut links);
        assert!(!link.exists());
    }
}

#[cfg(test)]
mod failure_tests {
    use std::collections::VecDeque;

    use super::*;

    fn event(name: &str) -> MpvIncoming {
        MpvIncoming::Event { event: name.into(), name: None, data: None, reason: None, entry: None }
    }

    fn ytdl(text: &str) -> MpvIncoming {
        MpvIncoming::Log { prefix: "ytdl_hook".into(), text: text.into() }
    }

    /// mpv hands out a queued event before the log lines it holds: the end of the file
    /// can come before the ytdl_hook's verdict.
    #[tokio::test(start_paused = true)]
    async fn the_reason_logged_after_the_end_of_the_file_is_waited_for() {
        let (tx, mut raw) = mpsc::unbounded_channel();
        tx.send(event("idle")).unwrap();
        tx.send(ytdl("youtube-dl failed: not found or not enough permissions\n")).unwrap();
        let (mut deferred, mut log) = (VecDeque::new(), String::new());
        let message = failure_reason(&mut raw, &mut deferred, &mut log).await;
        assert!(message.contains("yt-dlp is not installed"), "{message}");
        assert_eq!(deferred, [event("idle")], "the other event is kept for later");
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_reason_the_failure_comes_after_a_short_wait() {
        let (_tx, mut raw) = mpsc::unbounded_channel();
        let (mut deferred, mut log) = (VecDeque::new(), String::new());
        let started = tokio::time::Instant::now();
        let message = failure_reason(&mut raw, &mut deferred, &mut log).await;
        assert_eq!(message, "mpv could not open the media");
        assert_eq!(started.elapsed(), LOG_GRACE);
    }

    #[tokio::test(start_paused = true)]
    async fn a_reason_logged_before_needs_no_wait() {
        let (_tx, mut raw) = mpsc::unbounded_channel();
        let (mut deferred, mut log) = (VecDeque::new(), String::new());
        log.push_str("ERROR: [youtube] x: Video unavailable\n");
        let started = tokio::time::Instant::now();
        let message = failure_reason(&mut raw, &mut deferred, &mut log).await;
        assert_eq!(message, "yt-dlp: [youtube] x: Video unavailable");
        assert_eq!(started.elapsed(), Duration::ZERO);
    }
}

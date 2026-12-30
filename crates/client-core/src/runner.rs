//! Runs the client machine: feeds it what the UI, the connection, the player, the
//! downloader and the disk say, and does what it asks. Nothing here waits for a player,
//! the disk or the network: slow work runs in tasks of its own and comes back as input.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sppy_client_machine::ClientMachine;
use sppy_client_machine::io::{ConnInput, DownloadInput, Effect, Input, PlayerInput, Purpose};
use sppy_player::{PlayerError, PlayerLauncher, PlayerResult};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::AbortHandle;
use tokio::time::Instant;

use crate::api::{Snapshot, UiCommand, UiEvent};
use crate::cache::MediaCache;
use crate::config::ClientConfig;
use crate::connection::{ConnEvent, ConnectionHandle, spawn_connection_at};
use crate::download::{DownloadEvent, Downloader};
use crate::local_index::LocalIndex;
use crate::locate::Lookups;
use crate::player_task::{COMMAND_TIMEOUT, PlayerTaskEvent, PlayerTaskHandle, spawn_player_task};
use crate::relay::Relay;

const TICK: Duration = Duration::from_millis(250);
/// The longest a download from the server may go without a byte.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct Runner<L: PlayerLauncher> {
    machine: ClientMachine,
    launcher: Arc<L>,
    epoch: Instant,
    state_tx: watch::Sender<Snapshot>,
    events_tx: broadcast::Sender<UiEvent>,
    conn: Option<ConnectionHandle>,
    /// Carries media to the player from a server with a pinned certificate.
    relay: Option<Relay>,
    /// The clock offset the machine was last told.
    clock_told: Option<i64>,
    player: Option<PlayerTaskHandle>,
    player_events: Option<mpsc::UnboundedReceiver<PlayerTaskEvent>>,
    launched_tx: mpsc::UnboundedSender<PlayerResult<L::P>>,
    launched_rx: mpsc::UnboundedReceiver<PlayerResult<L::P>>,
    downloader: Downloader,
    downloads: mpsc::UnboundedReceiver<DownloadEvent>,
    cache: Arc<MediaCache>,
    cache_limit_bytes: u64,
    http: reqwest::Client,
    /// Fetches the VobSub pairs of the current item.
    subtitles: Option<AbortHandle>,
    index: IndexTask,
    lookups: Lookups,
    /// What the tasks this runner started found.
    results_tx: mpsc::UnboundedSender<Input>,
    results_rx: mpsc::UnboundedReceiver<Input>,
}

impl<L: PlayerLauncher> Runner<L> {
    pub(crate) fn new(
        config: ClientConfig,
        launcher: L,
        epoch: Instant,
        state_tx: watch::Sender<Snapshot>,
        events_tx: broadcast::Sender<UiEvent>,
    ) -> Self {
        let cache_dir = config.media_cache_dir();
        let cache_limit_bytes = config.cache_limit_gb.saturating_mul(1 << 30);
        let machine = ClientMachine::new(config.machine_settings(cache_dir.clone()));
        // A server that answers and then sends nothing would hold a download, or a subtitle
        // the item waits for, for ever.
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(READ_TIMEOUT)
            // It asks only the relay, on this computer.
            .no_proxy()
            .build()
            .unwrap_or_default();
        let (downloader, downloads) = if config.download_backoff_ms.is_empty() {
            Downloader::spawn(http.clone())
        } else {
            Downloader::with_backoff(
                http.clone(),
                config.download_backoff_ms.iter().map(|ms| Duration::from_millis(*ms)).collect(),
            )
        };
        let (launched_tx, launched_rx) = mpsc::unbounded_channel();
        let (results_tx, results_rx) = mpsc::unbounded_channel();
        let runner = Runner {
            machine,
            launcher: Arc::new(launcher),
            epoch,
            state_tx,
            events_tx,
            conn: None,
            relay: None,
            clock_told: None,
            player: None,
            player_events: None,
            launched_tx,
            launched_rx,
            downloader,
            downloads,
            cache: Arc::new(MediaCache::new(cache_dir, cache_limit_bytes)),
            cache_limit_bytes,
            http,
            subtitles: None,
            index: IndexTask::new(),
            lookups: Lookups::default(),
            results_tx,
            results_rx,
        };
        runner.index.scan(config.media_folders());
        runner.report_cache_use();
        runner
    }

    pub(crate) async fn run(mut self, mut cmd_rx: mpsc::UnboundedReceiver<UiCommand>) {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => match cmd {
                    Some(cmd) => self.step(Input::Ui(cmd)),
                    None => return,
                },
                ev = next_conn_event(&mut self.conn) => self.on_conn_event(ev),
                ev = next_player_event(&mut self.player_events) => self.on_player_event(ev),
                Some(launched) = self.launched_rx.recv() => self.on_launched(launched),
                Some(ev) = self.downloads.recv() => self.step(Input::Download(match ev {
                    DownloadEvent::Progress { file_id, bytes, total } => {
                        DownloadInput::Progress { file_id, bytes, total }
                    }
                    DownloadEvent::Done { file_id } => DownloadInput::Done { file_id },
                    DownloadEvent::Failed { file_id, attempts } => {
                        DownloadInput::Failed { file_id, attempts }
                    }
                })),
                Some(files) = self.index.rx.recv() => self.step(Input::LocalScanned { files }),
                Some(input) = self.results_rx.recv() => self.step(input),
                _ = tick.tick() => self.step(Input::Tick),
            }
            self.tell_clock();
            let now = self.now();
            self.state_tx.send_replace(self.machine.snapshot(now));
        }
    }

    fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    fn step(&mut self, input: Input) {
        let now = self.now();
        for effect in self.machine.handle(now, input) {
            self.dispatch(effect);
        }
    }

    /// The machine follows the room on the server's clock, which the connection estimates.
    fn tell_clock(&mut self) {
        let offset = self.conn.as_ref().and_then(|c| c.clock.lock().expect("clock").offset_ms());
        if offset != self.clock_told {
            self.clock_told = offset;
            self.step(Input::Clock(offset));
        }
    }

    fn on_conn_event(&mut self, ev: Option<ConnEvent>) {
        let input = match ev {
            None => {
                self.conn = None;
                ConnInput::Ended
            }
            Some(ConnEvent::Connected { welcome, resumed }) => {
                ConnInput::Connected { welcome, resumed }
            }
            Some(ConnEvent::Message(msg)) => ConnInput::Message(msg),
            Some(ConnEvent::Disconnected { reason }) => {
                tracing::info!("disconnected: {reason}");
                ConnInput::Disconnected { reason }
            }
            Some(ConnEvent::Reconnecting { attempt, reason, refused }) => {
                tracing::debug!("reconnecting (attempt {attempt}): {reason}");
                ConnInput::Reconnecting { attempt, reason, refused }
            }
            Some(ConnEvent::Rejected { code, message }) => ConnInput::Rejected { code, message },
        };
        self.step(Input::Conn(input));
    }

    fn on_player_event(&mut self, ev: Option<PlayerTaskEvent>) {
        let input = match ev {
            // Its task ended without a word: only when the runner dropped it.
            None => {
                self.player_events = None;
                return;
            }
            Some(PlayerTaskEvent::Event(ev)) => PlayerInput::Event(ev),
            Some(PlayerTaskEvent::CommandFailed { cmd, timed_out, message }) => {
                PlayerInput::CommandFailed { cmd, timed_out, message }
            }
            Some(PlayerTaskEvent::Gone { code }) => {
                self.player = None;
                self.player_events = None;
                PlayerInput::Gone { code }
            }
        };
        self.step(Input::Player(input));
    }

    fn on_launched(&mut self, launched: PlayerResult<L::P>) {
        let input = match launched {
            Ok(player) => {
                let (handle, events) = spawn_player_task(player, COMMAND_TIMEOUT);
                let capabilities = handle.capabilities();
                self.player = Some(handle);
                self.player_events = Some(events);
                PlayerInput::Launched { capabilities }
            }
            Err(e) => PlayerInput::LaunchFailed {
                not_installed: match &e {
                    PlayerError::NotInstalled { player, path } => {
                        Some((player.to_string(), path.clone()))
                    }
                    _ => None,
                },
                message: e.to_string(),
            },
        };
        self.step(Input::Player(input));
    }

    /// Hand a result back to the loop; the loop outlives every task it starts.
    fn give_back(&self) -> mpsc::UnboundedSender<Input> {
        self.results_tx.clone()
    }

    fn stop_subtitles(&mut self) {
        if let Some(fetching) = self.subtitles.take() {
            fetching.abort();
        }
    }

    fn report_cache_use(&self) {
        let (cache, back) = (self.cache.clone(), self.give_back());
        tokio::task::spawn_blocking(move || {
            let _ = back.send(Input::CacheUsed { bytes: cache.used_bytes() });
        });
    }

    fn dispatch(&mut self, effect: Effect) {
        match effect {
            Effect::Send(msg) => {
                if let Some(c) = &self.conn {
                    let _ = c.tx.send(msg);
                }
            }
            Effect::Telemetry(telemetry) => {
                if let Some(c) = &self.conn {
                    c.telemetry.send_replace(telemetry);
                }
            }
            Effect::Connect { addr, auth, nickname } => {
                self.relay = None;
                let conn = spawn_connection_at(addr.clone(), auth, nickname, self.epoch);
                // The server's media are read through the relay, which checks the pin and
                // adds the session token: neither goes into the URLs the player gets.
                let relay = crate::relay::start(
                    addr.http_base(),
                    addr.pin.as_deref(),
                    conn.session_token.clone(),
                );
                let told = match relay {
                    Ok(relay) => {
                        let base = relay.base.clone();
                        self.relay = Some(relay);
                        Ok(base)
                    }
                    Err(e) => Err(e.to_string()),
                };
                let _ = self.results_tx.send(Input::Relay(told));
                self.conn = Some(conn);
            }
            Effect::Disconnect => {
                // Dropping the connection says goodbye to the server.
                self.conn = None;
                self.relay = None;
                self.stop_subtitles();
            }
            Effect::LaunchPlayer => {
                let (launcher, back) = (self.launcher.clone(), self.launched_tx.clone());
                tokio::spawn(async move {
                    let _ = back.send(launcher.launch().await);
                });
            }
            Effect::KillPlayer => {
                // Its task ends and drops the player, which kills it; nothing more of it
                // reaches the machine.
                self.player = None;
                self.player_events = None;
            }
            Effect::Player(cmd) => {
                if let Some(p) = &self.player {
                    p.send(cmd);
                }
            }
            Effect::Locate { item_id, purpose, request, epoch } => {
                let (index, cache, back) =
                    (self.index.index.clone(), self.cache.clone(), self.give_back());
                let (request, touch) = (Arc::new(request), purpose == Purpose::Current);
                let asked = request.clone();
                self.lookups.start(
                    purpose,
                    move || crate::locate::in_my_folders(&index, &asked),
                    move || crate::locate::in_the_cache(&cache, &request, touch),
                    crate::locate::PATIENCE,
                    move |found| {
                        let _ = back.send(Input::Located { item_id, purpose, found, epoch });
                    },
                );
            }
            Effect::Download { job, priority } => self.downloader.enqueue(job, priority),
            Effect::CancelDownload(file_id) => self.downloader.cancel(&file_id),
            Effect::FetchSubtitles { item_id, files, epoch } => {
                // Those of the item before may be endless, and take as much of the disk.
                self.stop_subtitles();
                let (http, max, back) =
                    (self.http.clone(), self.cache_limit_bytes, self.give_back());
                let fetching = tokio::spawn(async move {
                    crate::download::fetch_subtitles(&http, &files, max).await;
                    let _ = back.send(Input::SubtitlesFetched { item_id, epoch });
                });
                self.subtitles = Some(fetching.abort_handle());
            }
            Effect::CancelSubtitles => self.stop_subtitles(),
            Effect::Fingerprint { item_id, path, epoch } => {
                let back = self.give_back();
                tokio::task::spawn_blocking(move || {
                    let result = sppy_common::media::fingerprint(&path).map_err(|e| e.to_string());
                    let _ = back.send(Input::Fingerprinted { item_id, path, result, epoch });
                });
            }
            Effect::ScanLocal(roots) => self.index.scan(roots),
            Effect::EvictCache { protected } => {
                let (cache, back) = (self.cache.clone(), self.give_back());
                tokio::task::spawn_blocking(move || {
                    cache.evict(&protected);
                    let _ = back.send(Input::CacheUsed { bytes: cache.used_bytes() });
                });
            }
            Effect::ClearCache { protected } => {
                let (cache, back, events) =
                    (self.cache.clone(), self.give_back(), self.events_tx.clone());
                tokio::task::spawn_blocking(move || {
                    if let Err(e) = cache.clear(&protected) {
                        let _ = events.send(UiEvent::Error(format!(
                            "Not all of the cache could be cleared: {e}"
                        )));
                    }
                    let _ = back.send(Input::CacheUsed { bytes: cache.used_bytes() });
                });
            }
            Effect::Emit(ev) => {
                let _ = self.events_tx.send(ev);
            }
        }
    }
}

async fn next_conn_event(conn: &mut Option<ConnectionHandle>) -> Option<ConnEvent> {
    match conn {
        Some(c) => c.events.recv().await,
        None => std::future::pending().await,
    }
}

async fn next_player_event(
    events: &mut Option<mpsc::UnboundedReceiver<PlayerTaskEvent>>,
) -> Option<PlayerTaskEvent> {
    match events {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// The local index, scanned in the background when the folders are set (or "Rescan").
/// Lookups use the previous index until a scan finishes; a scan superseded by a newer
/// one is dropped.
struct IndexTask {
    index: Arc<Mutex<LocalIndex>>,
    generation: Arc<AtomicU64>,
    tx: mpsc::UnboundedSender<usize>,
    /// Number of files after each scan.
    rx: mpsc::UnboundedReceiver<usize>,
}

impl IndexTask {
    fn new() -> IndexTask {
        let (tx, rx) = mpsc::unbounded_channel();
        IndexTask { index: Default::default(), generation: Default::default(), tx, rx }
    }

    fn scan(&self, roots: Vec<std::path::PathBuf>) {
        let generation = self.generation.clone();
        let this = generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (index, tx) = (self.index.clone(), self.tx.clone());
        tokio::task::spawn_blocking(move || {
            let fresh = LocalIndex::scan(&roots);
            let mut current = index.lock().expect("local index");
            if generation.load(Ordering::SeqCst) != this {
                return;
            }
            // Fingerprints of unchanged files stay valid.
            let fresh = fresh.with_fingerprints(current.take_fingerprints());
            let n = fresh.len();
            *current = fresh;
            let _ = tx.send(n);
        });
    }
}

//! sppy server library: room state machine, media library, HTTP/WebSocket endpoints.

pub mod clock;
pub mod config;
mod disks;
pub mod error;
mod http;
mod hub;
pub mod library;
mod listing;
mod looks;
mod media;
mod outbound;
pub mod paths;
mod persist;
pub mod places;
mod rate;
pub mod room;
pub mod rooms;
mod scanner;
pub mod tls;
pub mod tokens;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};

use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

pub use config::{MediaRoot, ServerConfig};
pub use error::ServerError;
pub use http::MAX_MESSAGE_BURST;
pub use media::MAX_DOWNLOADS;
pub use places::{MAX_MEMBERS, MAX_NEWCOMERS, MAX_NEWCOMERS_PER_ADDRESS};

use crate::clock::ServerClock;
use crate::hub::folders::{Adding, Event, SharedFolders};
use crate::hub::work::{Settings, Work};
use crate::hub::{Hub, HubInput};
use crate::scanner::{Metadata, Scanner};

const HTTP_SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// A running server. Dropping it does not stop the server; call [`ServerHandle::shutdown`].
pub struct ServerHandle {
    pub local_addr: SocketAddr,
    pub host_token: String,
    /// What links pin of the server's TLS certificate (`sppys://…/<token>#<pin>`).
    pub cert_pin: String,
    invite: Arc<RwLock<String>>,
    library_key: library::LibraryKey,
    hub: mpsc::UnboundedSender<HubInput>,
    stop_http: oneshot::Sender<()>,
    http_task: JoinHandle<()>,
}

impl ServerHandle {
    pub fn invite_token(&self) -> String {
        self.invite.read().expect("invite lock").clone()
    }

    /// The id this server gives the file at `rel_path` in the shared folder at `root_path`.
    pub fn file_id(
        &self,
        root_path: &std::path::Path,
        rel_path: &std::path::Path,
    ) -> sppy_proto::FileId {
        library::file_id(&self.library_key, root_path, rel_path)
    }

    /// Replace the shared folders (the embedding app saves them itself) and rescan.
    pub fn set_media_folders(&self, roots: Vec<MediaRoot>) {
        let _ = self.hub.send(HubInput::Folders(Event::Set(roots)));
    }

    /// Tell clients we are going away, save state and stop listening.
    pub async fn shutdown(self) {
        let (done_tx, done_rx) = oneshot::channel();
        if self.hub.send(HubInput::Shutdown { done: done_tx }).is_ok() {
            let _ = done_rx.await;
        }
        let _ = self.stop_http.send(());
        // Open media streams (a player holding a Range response) would keep a graceful
        // shutdown waiting forever: give them a moment, then stop listening anyway.
        let mut http_task = self.http_task;
        if tokio::time::timeout(HTTP_SHUTDOWN_GRACE, &mut http_task).await.is_err() {
            tracing::info!("open connections did not finish; stopping the HTTP server");
            http_task.abort();
            // Only then is the port free.
            let _ = http_task.await;
        }
    }
}

/// How the server is run.
#[derive(Debug, Clone, Default)]
pub struct StartOptions {
    /// The config file the server was loaded from: folder changes made by the host are
    /// saved there. Without it they last until the server stops.
    pub config_file: Option<PathBuf>,
    /// The host may add folders only inside `media_root`, and none without it. For the
    /// headless server, whose host link may be given to someone other than the machine's
    /// owner; the app's own server shares its user's folders.
    pub require_media_root: bool,
}

/// Start a server: load tokens from `data_dir`, bind `config.listen`, spawn the room hub.
pub async fn start(config: ServerConfig, data_dir: PathBuf) -> Result<ServerHandle, ServerError> {
    start_with(config, data_dir, StartOptions::default()).await
}

/// [`start`] with options.
pub async fn start_with(
    config: ServerConfig,
    data_dir: PathBuf,
    options: StartOptions,
) -> Result<ServerHandle, ServerError> {
    if config.max_participants == 0 {
        let e = "max_participants is 0, so nobody could join: set it to 1 or more";
        return Err(ServerError::Config(e.into()));
    }
    // Tokens are not logged: the app shows the links, sppy-server prints them on every start.
    let room_config = config::room_config(&config, sppy_proto::RoomId::main());
    let mut slots = vec![hub::open_room(&data_dir, room_config.clone())?];
    for name in rooms::list(&data_dir) {
        let id = sppy_proto::RoomId(name.clone());
        let dir = rooms::room_dir(&data_dir, &name);
        match hub::open_room(&dir, room::RoomConfig { room_id: id, ..room_config.clone() }) {
            Ok(slot) => slots.push(slot),
            // The others are fine. It opens once its files are, like one added meanwhile.
            Err(e) => tracing::error!("cannot open room {name}: {e}"),
        }
    }
    let main_tokens = slots[0].tokens.clone();
    let tls = tls::load_or_create(&data_dir)?;
    let key = library::LibraryKey::load_or_create(&data_dir)?;
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .map_err(|source| ServerError::Bind { addr: config.listen, source })?;
    let local_addr = listener.local_addr()?;

    let clock = ServerClock::new();
    // Quick scan now (no hashing); fingerprints not known from before follow in the
    // background. The known ones cannot wait: the rooms take over what the library says, and
    // a playlist saved without them would not find a file that is moved later.
    let (roots, scan_key) = (config.media.clone(), key.clone());
    let links = match config.allow_outside_links {
        true => library::OutsideLinks::Followed,
        false => library::OutsideLinks::LeftOut,
    };
    let cache_dir = data_dir.clone();
    let (hub_tx, hub_rx) = mpsc::unbounded_channel();
    let back_tx = hub_tx.clone();
    let scanner = Scanner::new(move || {
        let _ = back_tx.send(HubInput::Folders(Event::Back));
    });
    let quick = scanner.clone();
    let scan = move || {
        let mut cache = library::FingerprintCache::load(&cache_dir);
        quick.scan(&scan_key, &roots, links, &mut cache, Metadata::Known).library
    };
    let library = tokio::task::spawn_blocking(scan)
        .await
        .map_err(|e| ServerError::State(format!("library scan failed: {e}")))?;
    for slot in &mut slots {
        let _ = slot.room.set_library(clock.now_ms(), library.file_infos());
    }
    let media =
        Arc::new(media::SharedMedia { library: RwLock::new(library), ..Default::default() });

    let adding = match (&config.media_root, options.require_media_root) {
        (Some(root), _) => Adding::Within(root.clone()),
        (None, true) => Adding::NoMediaRoot,
        (None, false) => Adding::Anywhere,
    };
    let folders =
        SharedFolders::new(config.media.clone(), config.allow_remote_media_changes, adding);
    let settings = Settings {
        data_dir: data_dir.clone(),
        links,
        key: key.clone(),
        config_file: options.config_file,
        hash_delay: std::time::Duration::from_millis(config.hash_delay_ms),
    };
    let work = Work::new(settings, scanner, hub_tx.clone());
    let hub = Hub::new(slots, clock, data_dir, room_config, media.clone(), folders, work);
    tokio::spawn(hub.run(hub_rx));

    let state = http::AppState {
        hub: hub_tx.clone(),
        clock,
        ping_timeout_ms: config.ping_timeout_ms,
        next_conn_id: Arc::new(AtomicU64::new(1)),
        media,
    };
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let app = http::router(state);
    let listener = tls::Listener::new(listener, tls.acceptor, config.max_connections_per_ip)?;
    let header_timeout = std::time::Duration::from_millis(config.header_timeout_ms);
    let http_task = tokio::spawn(http::serve::serve(listener, app, header_timeout, stop_rx));
    tracing::info!("listening on {local_addr}");
    Ok(ServerHandle {
        local_addr,
        host_token: main_tokens.host,
        cert_pin: tls.pin,
        invite: main_tokens.invite,
        library_key: key,
        hub: hub_tx,
        stop_http: stop_tx,
        http_task,
    })
}

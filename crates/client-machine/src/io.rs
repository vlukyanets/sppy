//! What the machine is told (inputs) and what it asks for (effects).

use std::collections::HashSet;
use std::path::PathBuf;

use sppy_common::link::ServerAddress;
use sppy_player_types::{Capabilities, PlayerCmd, PlayerEvent, TrackLanguages};
use sppy_proto::{
    ClientMsg, ErrorCode, FileId, Fingerprint, ItemId, LibraryList, ServerMsg, Telemetry, Welcome,
};
use sppy_sync::{CatchUp, SyncParams};

use crate::api::{AuthToken, DeliveryMode, LibraryProblem, UiCommand, UiEvent};

/// The machine's settings, taken from the client's configuration at start.
#[derive(Debug, Clone)]
pub struct MachineSettings {
    pub nickname: String,
    pub mode: DeliveryMode,
    pub prefetch_next: bool,
    pub cache_dir: PathBuf,
    pub cache_limit_bytes: u64,
    /// How long a library item waits for its fingerprint or the folder scan before it is
    /// downloaded or streamed.
    pub identify_wait_ms: u64,
    pub sync: SyncParams,
    pub catch_up: CatchUp,
    pub offset_ms: i64,
    pub languages: TrackLanguages,
    pub trusted_sites: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    Ui(UiCommand),
    Conn(ConnInput),
    /// The relay for the current connection is up at this base URL, or could not start.
    Relay(Result<String, String>),
    /// `server − local` in ms from the connection's clock estimate, when it changes.
    Clock(Option<i64>),
    Player(PlayerInput),
    Download(DownloadInput),
    Located {
        item_id: ItemId,
        purpose: Purpose,
        found: Located,
        /// The `epoch` of the effect it answers.
        epoch: u64,
    },
    Fingerprinted {
        item_id: ItemId,
        path: PathBuf,
        result: Result<Fingerprint, String>,
        epoch: u64,
    },
    SubtitlesFetched {
        item_id: ItemId,
        epoch: u64,
    },
    /// The library that `FetchLibrary` asked for, or why there is none to be had.
    LibraryFetched {
        list: Result<LibraryList, LibraryProblem>,
        epoch: u64,
    },
    /// It does not come; the fetch goes on.
    LibraryLate {
        epoch: u64,
    },
    /// The local folders were scanned: this many media files.
    LocalScanned {
        files: usize,
    },
    CacheUsed {
        bytes: u64,
    },
    Tick,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConnInput {
    Connected {
        welcome: Welcome,
        /// Back in the same seat with the session token (which the welcome replaces), not
        /// a new join.
        resumed: bool,
    },
    Message(ServerMsg),
    /// A live connection dropped; reconnect attempts follow.
    Disconnected {
        reason: String,
    },
    /// About to retry (1-based attempt number).
    Reconnecting {
        attempt: u32,
        reason: String,
        /// The server answered, but does not let us in yet; `None`: it was not reached.
        refused: Option<ErrorCode>,
    },
    /// The server refused us for good (bad token, version mismatch, …); the connection stops.
    Rejected {
        code: ErrorCode,
        message: String,
    },
    /// The connection's task ended.
    Ended,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerInput {
    Launched {
        capabilities: Capabilities,
    },
    /// `not_installed`: the player's name and the path it was looked for at.
    LaunchFailed {
        not_installed: Option<(String, String)>,
        message: String,
    },
    Event(PlayerEvent),
    CommandFailed {
        cmd: PlayerCmd,
        timed_out: bool,
        message: String,
    },
    /// The player ended; `code` is its exit code when it told one.
    Gone {
        code: Option<i32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadInput {
    Progress { file_id: FileId, bytes: u64, total: u64 },
    Done { file_id: FileId },
    Failed { file_id: FileId, attempts: u32 },
}

/// What a lookup on this machine's disk is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// The item the room plays.
    Current,
    /// The item after it, to fetch ahead.
    Next,
}

/// What to look for on this machine for an item.
#[derive(Debug, Clone, PartialEq)]
pub struct LocateRequest {
    /// Found in the local folders by this fingerprint.
    pub fingerprint: Option<Fingerprint>,
    /// Found in the cache under this id (and only if it matches the fingerprint).
    pub file_id: Option<FileId>,
    /// Cache paths of the item's subtitles (a VobSub `.idx`; its `.sub` is beside it).
    pub subtitle_paths: Vec<PathBuf>,
}

/// What a lookup found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Located {
    pub local: Option<PathBuf>,
    /// A complete cached copy that matches the fingerprint (one that does not is deleted).
    pub cached: Option<PathBuf>,
    /// Per requested subtitle path: on disk (for a VobSub: both of its files).
    pub subtitles_present: Vec<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DownloadJob {
    pub file_id: FileId,
    pub url: String,
    /// Final location; data goes to `<dest>.part` until complete.
    pub dest: PathBuf,
    /// `(url, path)` of subtitles fetched after the video (best effort).
    pub subs: Vec<(String, PathBuf)>,
    /// The size the fingerprint promises: a server announcing another size is refused.
    pub total_hint: Option<u64>,
    /// The fingerprint's hash: the finished file must have it.
    pub hash: Option<String>,
    /// The cache limit: the file and its subtitles together may not take more.
    pub max_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    Current,
    Prefetch,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Send(ClientMsg),
    /// What the next ping tells of the item, in place of what no ping has told yet.
    Telemetry(Option<Telemetry>),
    Connect {
        addr: ServerAddress,
        auth: AuthToken,
        nickname: String,
    },
    Disconnect,
    LaunchPlayer,
    KillPlayer,
    Player(PlayerCmd),
    /// Work for an item of the current server: `epoch` ([`crate::ClientMachine::epoch`])
    /// comes back with the result, which is dropped once the machine is on another server
    /// (item ids are numbers each server counts on its own).
    Locate {
        item_id: ItemId,
        purpose: Purpose,
        request: LocateRequest,
        epoch: u64,
    },
    Download {
        job: DownloadJob,
        priority: Priority,
    },
    CancelDownload(FileId),
    FetchSubtitles {
        item_id: ItemId,
        files: Vec<(String, PathBuf)>,
        epoch: u64,
    },
    /// Fetch the server's library, however often it takes. Asked for one at a time.
    FetchLibrary {
        epoch: u64,
    },
    /// Nobody waits for what `FetchSubtitles` fetches any more.
    CancelSubtitles,
    Fingerprint {
        item_id: ItemId,
        path: PathBuf,
        epoch: u64,
    },
    ScanLocal(Vec<PathBuf>),
    EvictCache {
        protected: HashSet<FileId>,
    },
    ClearCache {
        protected: HashSet<FileId>,
    },
    Emit(UiEvent),
}

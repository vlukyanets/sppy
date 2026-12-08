//! Public interface of the client core: commands in, snapshots and events out.

use std::collections::HashMap;
use std::path::PathBuf;

use sppy_player::PlayerLauncher;
use sppy_proto::{
    ChatMessage, ControlMode, ErrorCode, ItemId, LibraryNode, ParticipantId, PlaybackState,
    ProgressEntry, RoomState, Source,
};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::Instant;

use crate::config::{ClientConfig, DeliveryMode};

#[derive(Debug, Clone, PartialEq)]
pub enum UiCommand {
    /// Join with an invite link (`sppys://host:port/<token>#<pin>`).
    Connect {
        address: String,
        nickname: String,
    },
    /// Join the embedded server (listening on `listen`) with the host token, as `nickname`
    /// (the one in the form now, not the one the app started with), over TLS pinning its
    /// certificate (`pin`).
    BecomeHostConnect {
        listen: std::net::SocketAddr,
        host_token: String,
        nickname: String,
        /// The server's certificate: the app reaches its own server over TLS too.
        pin: String,
    },
    Disconnect,
    Play,
    Pause,
    Seek(u64),
    SetSpeed(f64),
    PlaylistAdd(Vec<Source>),
    PlaylistRemove(ItemId),
    PlaylistMove {
        item_id: ItemId,
        after: Option<ItemId>,
    },
    PlaylistSelect(ItemId),
    /// Put the items after the current one in a random order.
    PlaylistShuffle,
    SetWatched(ItemId, bool),
    SetRepeat(sppy_proto::Repeat),
    Chat(String),
    GetLibrary,
    SetControlMode(ControlMode),
    /// Host: what the room does about participants who fall behind.
    SetLagPolicy(sppy_proto::LagPolicy),
    /// Host: whether a new item also waits for everyone to press Ready.
    SetReadyCheck(bool),
    /// Ready (or no longer) for the current item to start.
    SetReady(bool),
    SetCanControl(ParticipantId, bool),
    Kick(ParticipantId),
    RotateInvite,
    RescanLibrary,
    OpenPlayer,
    /// Close the player and start it again (e.g. after changing its path or arguments).
    RestartPlayer,
    /// Host: end the current wait even though some participants are not ready.
    StartWithoutWaiting,
    SetMode(DeliveryMode),
    /// Host: share a folder of the server's machine.
    AddServerFolder {
        path: String,
        name: Option<String>,
    },
    /// Host: stop sharing a server folder.
    RemoveServerFolder {
        name: String,
    },
    /// Folders searched for local copies (see [`crate::config::ClientConfig::media_folders`]);
    /// scans them again even when unchanged.
    SetMediaFolders(Vec<std::path::PathBuf>),
    ChooseLocalFile {
        item_id: ItemId,
        path: PathBuf,
    },
    ClearCache,
    /// Open this item's link (see [`Snapshot::link_question`]).
    AllowLink(ItemId),
    /// Do not open this item's link; the room goes on without me.
    SkipLink(ItemId),
    /// Sites whose links play without asking (saved by the app).
    SetTrustedSites(Vec<String>),
    /// Preferred audio and subtitle languages; apply from the next item.
    SetTrackLanguages(sppy_player::TrackLanguages),
    /// How the player catches up with the room (applies at once).
    SetCatchUp(sppy_sync::CatchUp),
    /// My player's offset from the room, in ms ([`crate::config::PlayerConfig::offset_ms`]).
    SetOffset(i64),
    /// Take the room back to where it was before its last jump ([`Snapshot::undo_seek`]).
    UndoSeek,
}

/// Someone else's link to a site not trusted yet is the current item: open it or not?
#[derive(Debug, Clone, PartialEq)]
pub struct LinkQuestion {
    pub item_id: ItemId,
    /// The site the player would connect to.
    pub site: String,
    /// Who added it.
    pub added_by: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum ConnState {
    #[default]
    Idle,
    Connecting,
    Connected,
    Reconnecting {
        attempt: u32,
    },
    Rejected(ErrorCode),
}

/// The room's last jump, which can be taken back for a while ([`UiCommand::UndoSeek`]).
#[derive(Debug, Clone, PartialEq)]
pub struct UndoSeek {
    pub item_id: ItemId,
    /// Where the room was.
    pub back_to_ms: u64,
    pub to_ms: u64,
    /// Who jumped.
    pub by: String,
}

/// The folders a server shares, as its host sees them.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerFolders {
    pub folders: Vec<sppy_proto::MediaFolder>,
    /// The server lets the host change them.
    pub editable: bool,
    /// Which folders the host may add.
    pub adding: sppy_proto::FolderAdding,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalStatus {
    pub mode: DeliveryMode,
    pub cache_used_bytes: u64,
    /// Video files found in the media folders; `None` while scanning.
    pub indexed_files: Option<usize>,
}

/// Everything the UI needs to draw.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub connection: ConnState,
    pub me: Option<ParticipantId>,
    pub is_host: bool,
    pub room: Option<RoomState>,
    /// The room's playlist (it comes apart from the room: it changes less often).
    pub playlist: Vec<sppy_proto::Item>,
    pub playback: Option<PlaybackState>,
    pub progress: HashMap<ParticipantId, ProgressEntry>,
    pub library: Option<Vec<LibraryNode>>,
    pub invite_token: Option<String>,
    /// Host only: the folders the server shares.
    pub server_folders: Option<ServerFolders>,
    pub player_open: bool,
    /// The local player's position (extrapolated), once a file is loaded.
    pub player_position_ms: Option<u64>,
    pub chat_history: Vec<ChatMessage>,
    pub local: LocalStatus,
    /// `server_time − local_time` relative to [`ClientHandle::epoch`].
    pub server_offset_ms: Option<i64>,
    pub link_question: Option<LinkQuestion>,
    pub undo_seek: Option<UndoSeek>,
}

impl Snapshot {
    /// Whether I may control playback and edit the playlist (spec §4.4).
    pub fn can_control(&self) -> bool {
        let (Some(me), Some(room)) = (self.me, &self.room) else { return false };
        let Some(p) = room.participants.iter().find(|p| p.id == me) else { return false };
        p.is_host
            || match room.control_mode {
                ControlMode::Everyone => true,
                ControlMode::HostOnly => false,
                ControlMode::Selected => p.can_control,
            }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum UiEvent {
    Chat(ChatMessage),
    Notice(String),
    Error(String),
    /// The server owner's message of the day, once per join.
    Motd(String),
    /// The player could not be started (e.g. mpv not installed): show it prominently.
    PlayerUnavailable(String),
}

pub struct ClientHandle {
    pub commands: mpsc::UnboundedSender<UiCommand>,
    pub state: watch::Receiver<Snapshot>,
    pub events: broadcast::Receiver<UiEvent>,
    events_tx: broadcast::Sender<UiEvent>,
    pub epoch: Instant,
}

/// The other ends of a [`ClientHandle::detached`] handle.
pub struct DetachedEnds {
    pub commands: mpsc::UnboundedReceiver<UiCommand>,
    pub state: watch::Sender<Snapshot>,
    pub events: broadcast::Sender<UiEvent>,
}

impl ClientHandle {
    /// A handle with no session behind it: whoever holds the ends reads the commands and
    /// sets the snapshot and events. For testing a UI without a server or a player.
    pub fn detached() -> (Self, DetachedEnds) {
        let (commands, cmd_rx) = mpsc::unbounded_channel();
        let (state_tx, state) = watch::channel(Snapshot::default());
        let (events_tx, events) = broadcast::channel(256);
        let handle = ClientHandle {
            commands,
            state,
            events,
            events_tx: events_tx.clone(),
            epoch: Instant::now(),
        };
        (handle, DetachedEnds { commands: cmd_rx, state: state_tx, events: events_tx })
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<UiEvent> {
        self.events_tx.subscribe()
    }

    /// Where the room should be right now (for progress display and tests).
    pub fn expected_position_ms(&self) -> Option<u64> {
        let s = self.state.borrow();
        let offset = s.server_offset_ms?;
        let now_local = u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX);
        let now_server = now_local.saturating_add_signed(offset);
        Some(s.playback.as_ref()?.expected_position_ms(now_server))
    }
}

/// Start the client core. The player is launched once connected.
pub fn spawn_client<L: PlayerLauncher>(config: ClientConfig, launcher: L) -> ClientHandle {
    let (commands, cmd_rx) = mpsc::unbounded_channel();
    let mut initial = Snapshot::default();
    initial.local.mode = config.mode;
    let (state_tx, state) = watch::channel(initial);
    let (events_tx, events) = broadcast::channel(256);
    let epoch = Instant::now();
    let session =
        crate::session::Session::new(config, launcher, epoch, state_tx, events_tx.clone());
    tokio::spawn(session.run(cmd_rx));
    ClientHandle { commands, state, events, events_tx, epoch }
}

#[cfg(test)]
mod tests {
    use sppy_proto::*;

    use super::*;

    fn snap(mode: ControlMode, is_host: bool, can_control: bool) -> Snapshot {
        Snapshot {
            me: Some(ParticipantId(2)),
            room: Some(RoomState {
                room_id: RoomId::main(),
                participants: vec![Participant {
                    id: ParticipantId(2),
                    nickname: "me".into(),
                    is_host,
                    can_control,
                    connected: true,
                    status: MediaStatus::Loading,
                    ready: false,
                }],
                control_mode: mode,
                lag_policy: sppy_proto::LagPolicy::default(),
                ready_check: false,
                repeat: Default::default(),
                settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
            }),
            ..Snapshot::default()
        }
    }

    #[test]
    fn can_control_follows_spec_rules() {
        assert!(snap(ControlMode::Everyone, false, false).can_control());
        assert!(!snap(ControlMode::HostOnly, false, true).can_control());
        assert!(snap(ControlMode::HostOnly, true, false).can_control());
        assert!(!snap(ControlMode::Selected, false, false).can_control());
        assert!(snap(ControlMode::Selected, false, true).can_control());
        assert!(!Snapshot::default().can_control());
    }
}

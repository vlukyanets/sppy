//! What the UI sends and gets: commands in, snapshots and events out.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sppy_common::weblink::WebLink;
use sppy_proto::{
    ChatMessage, ControlMode, ErrorCode, ItemId, LibraryNode, ParticipantId, PlaybackState,
    ProgressEntry, Right, RoomState, Source,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryMode {
    #[default]
    Stream,
    Preload,
}

/// How to get into a room: as its host, or with an invite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthToken {
    Host(String),
    Invite(String),
}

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
    /// End the current wait even though some participants are not ready.
    StartWithoutWaiting,
    /// Whether the room waits for this participant (never false for a host).
    SetWait(ParticipantId, bool),
    /// Go on waiting for the one in [`Snapshot::delay_hint`].
    DismissDelayHint,
    /// Open the current item once more after the player could not (see [`Snapshot::broken`]).
    RetryItem,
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
    /// Open this link (see [`Snapshot::link_question`]). The link, not its item: the server
    /// can put another one in its place while the question is read.
    AllowLink(WebLink),
    /// Do not open this item's link; the room goes on without me.
    SkipLink(ItemId),
    /// Sites whose links play without asking (saved by the app).
    SetTrustedSites(Vec<String>),
    /// Preferred audio and subtitle languages; apply from the next item.
    SetTrackLanguages(sppy_player_types::TrackLanguages),
    /// How the player catches up with the room (applies at once).
    SetCatchUp(sppy_sync::CatchUp),
    /// My player's offset from the room, in ms ([`crate::config::PlayerConfig::offset_ms`]).
    SetOffset(i64),
    /// Take the room back to where it was before its last jump ([`Snapshot::undo_seek`]).
    UndoSeek,
}

/// A link I did not add, to a site not trusted yet, is the current item: open it or not?
#[derive(Debug, Clone, PartialEq)]
pub struct LinkQuestion {
    pub item_id: ItemId,
    /// The player would connect to its [`WebLink::host`].
    pub link: WebLink,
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
        /// The server answered, but does not let us in yet; `None`: it was not reached.
        refused: Option<ErrorCode>,
    },
    Rejected(ErrorCode),
}

impl ConnState {
    /// Whether I am in a room, be it that the connection is just being made again.
    pub fn in_room(&self) -> bool {
        matches!(self, ConnState::Connected | ConnState::Reconnecting { .. })
    }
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

/// Someone has held the room up again and again during this item: go on without waiting for
/// them ([`UiCommand::SetWait`]) or not ([`UiCommand::DismissDelayHint`])?
#[derive(Debug, Clone, PartialEq)]
pub struct DelayHint {
    pub participant_id: ParticipantId,
    pub nickname: String,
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
    pub local: LocalStatus,
    /// `server_time − local_time` relative to [`ClientHandle::epoch`].
    pub server_offset_ms: Option<i64>,
    pub link_question: Option<LinkQuestion>,
    /// The player could not open the current item, or lost it: why.
    pub broken: Option<String>,
    pub undo_seek: Option<UndoSeek>,
    pub delay_hint: Option<DelayHint>,
    /// For whom the room has stopped until they have caught up; also in the waiting line.
    pub laggards: Vec<ParticipantId>,
}

impl Snapshot {
    /// Whether the server gets what is asked of it now: without a connection, requests are
    /// dropped.
    pub fn connected(&self) -> bool {
        self.connection == ConnState::Connected
    }

    /// Whether I may control playback and edit the playlist (spec §4.4).
    pub fn can_control(&self) -> bool {
        let (Some(me), Some(room)) = (self.me, &self.room) else { return false };
        room.allows(me, Right::Control)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum UiEvent {
    Chat(ChatMessage),
    /// The latest lines of the room's chat, at every (re)connection and before any
    /// [`UiEvent::Chat`] of it. Some of them may have come before.
    ChatHistory(Vec<ChatMessage>),
    Notice(String),
    Error(String),
    /// The server owner's message of the day, once per join.
    Motd(String),
    /// The player could not be started (e.g. mpv not installed): show it prominently.
    PlayerUnavailable(String),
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
                    waited_for: true,
                    connected: true,
                    status: PlayerReport::Loading,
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

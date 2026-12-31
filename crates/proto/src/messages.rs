use serde::{Deserialize, Serialize};

use crate::action::Action;
use crate::ids::{ParticipantId, ReqId, RunId};
use crate::library::{FolderAdding, MediaFolder};
use crate::notice::NoticeAction;
use crate::state::{ChatMessage, Item, PlaybackState, ProgressEntry, Report, RoomState, Telemetry};

/// How a client authenticates in `Hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Auth {
    Host { token: String },
    Invite { token: String },
    Resume { session_token: String },
}

/// Client → server messages (spec §5.2–5.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ClientMsg {
    Hello {
        protocol: u32,
        auth: Auth,
        nickname: String,
    },
    /// Asks for the time, and tells how the item arrives if there is news of it since the
    /// last ping.
    Ping {
        client_time_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        telemetry: Option<Telemetry>,
    },
    Bye,
    /// What my player is doing and whether I am ready, whenever that changes. The last one
    /// counts: the server may apply it a little later, but never drops it for one before it.
    Report(Report),
    Chat {
        text: String,
    },
    /// A request the server answers: with the change it makes, or with `Denied`.
    Command {
        req_id: ReqId,
        /// The start of an item it is about, if it is about one: a position in the item
        /// before means nothing in the next. The server refuses it once that run is over.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<RunId>,
        action: Action,
    },
}

impl ClientMsg {
    pub fn command(req_id: ReqId, action: Action) -> ClientMsg {
        ClientMsg::Command { req_id, run: None, action }
    }

    /// A command that means something only while `run` lasts.
    pub fn command_in(run: RunId, req_id: ReqId, action: Action) -> ClientMsg {
        ClientMsg::Command { req_id, run: Some(run), action }
    }

    /// A ping with no news of the item.
    pub fn ping(client_time_ms: u64) -> ClientMsg {
        ClientMsg::Ping { client_time_ms, telemetry: None }
    }
}

/// Error codes (spec §5.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum ErrorCode {
    BadToken,
    SessionExpired,
    VersionMismatch {
        server_protocol: u32,
    },
    NicknameTaken,
    RoomFull,
    NotPermitted,
    NotHost,
    UnknownItem,
    UnknownFile,
    InvalidRequest,
    /// Adding these items would make the playlist longer than the server allows.
    PlaylistFull {
        max_items: u32,
    },
    /// Adding these items would make the playlist's text (links, titles, subtitles)
    /// larger than the server allows: everyone gets the whole playlist with each change.
    PlaylistTooBig {
        max_bytes: u32,
    },
    /// Too many changes in a short time: try again in a moment.
    TooManyRequests,
    /// The command was about a start of an item that is over.
    RunOver,
    /// A media folder change was refused.
    MediaFolder {
        problem: MediaFolderProblem,
    },
}

/// Why a media folder cannot be added or removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaFolderProblem {
    /// The server does not allow changing folders remotely.
    ChangesDisabled,
    /// The path must be absolute on the server's machine.
    NotAbsolute,
    NotFound,
    NotAFolder,
    AlreadyShared,
    NameTaken,
    /// No shared folder with that name.
    UnknownFolder,
    /// The server could not save its config file.
    CannotSave,
    /// The folder is outside the server's `media_root`.
    OutsideMediaRoot,
    /// The server has no `media_root`, so folders cannot be added from the app.
    NoMediaRoot,
}

impl From<MediaFolderProblem> for ErrorCode {
    fn from(problem: MediaFolderProblem) -> Self {
        ErrorCode::MediaFolder { problem }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CloseReason {
    Kicked,
    ServerShutdown,
    ProtocolError,
}

/// Successful handshake reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Welcome {
    pub participant_id: ParticipantId,
    pub session_token: String,
    pub room: RoomState,
    pub playlist: Vec<Item>,
    pub playback: PlaybackState,
    pub chat_history: Vec<ChatMessage>,
    /// The server owner's message to everyone who joins (`motd` in its config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motd: Option<String>,
}

impl Welcome {
    /// Whether whoever it is for is a host of the room.
    pub fn is_host(&self) -> bool {
        self.room.participants.iter().any(|p| p.id == self.participant_id && p.is_host)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Event {
    Chat(ChatMessage),
    Notice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor: Option<ParticipantId>,
        action: NoticeAction,
    },
}

/// Server → client messages (spec §5.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ServerMsg {
    Welcome(Welcome),
    Reject {
        code: ErrorCode,
        message: String,
    },
    Pong {
        client_time_ms: u64,
        server_time_ms: u64,
    },
    Playback(PlaybackState),
    /// Who is in the room and its settings; sent on every change.
    Room(RoomState),
    /// The playlist, sent only when it changes: it can be long, and the room changes often.
    Playlist {
        items: Vec<Item>,
    },
    /// One item's details changed (its length, title or watched mark), not its place: the
    /// item alone, instead of the whole playlist.
    ItemChanged {
        item: Item,
    },
    ProgressBatch {
        entries: Vec<ProgressEntry>,
    },
    Event(Event),
    Denied {
        req_id: ReqId,
        code: ErrorCode,
    },
    /// Which library there is (on join and after every change), to be fetched as a
    /// [`crate::LibraryList`] unless the client has this version: it can take megabytes, and
    /// what the room says must not wait behind it.
    Library {
        version: String,
    },
    InviteToken {
        token: String,
    },
    /// To hosts: the server's shared folders (on join and after every change).
    MediaFolders {
        folders: Vec<MediaFolder>,
        editable: bool,
        adding: FolderAdding,
    },
    Closing {
        reason: CloseReason,
    },
}

/// Parse one client text frame.
pub fn decode_client(text: &str) -> Result<ClientMsg, serde_json::Error> {
    serde_json::from_str(text)
}

/// Parse one server text frame.
pub fn decode_server(text: &str) -> Result<ServerMsg, serde_json::Error> {
    serde_json::from_str(text)
}

/// Serialize a message into one text frame.
pub fn encode<T: Serialize>(msg: &T) -> String {
    serde_json::to_string(msg).expect("protocol messages always serialize")
}

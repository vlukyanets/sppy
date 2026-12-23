use serde::{Deserialize, Serialize};

use crate::ids::{ItemId, ParticipantId};
use crate::state::{ControlMode, LagPolicy, Repeat, Source};

/// What a client may ask the room to do. Each takes a right ([`Action::right`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Action {
    Play {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position_ms: Option<u64>,
    },
    Pause {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position_ms: Option<u64>,
    },
    Seek {
        position_ms: u64,
    },
    SetSpeed {
        speed: f64,
    },
    PlaylistAdd {
        sources: Vec<Source>,
        /// Insert after this item; `None` appends to the end.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<ItemId>,
    },
    PlaylistRemove {
        item_id: ItemId,
    },
    PlaylistMove {
        item_id: ItemId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<ItemId>,
    },
    PlaylistSelect {
        item_id: ItemId,
    },
    /// Put the items after the current one (all, without one) in a random order.
    PlaylistShuffle,
    SetWatched {
        item_id: ItemId,
        watched: bool,
    },
    SetRepeat {
        repeat: Repeat,
    },
    SetControlMode {
        mode: ControlMode,
    },
    /// Host: what the room does about participants who fall behind.
    SetLagPolicy {
        policy: LagPolicy,
    },
    /// Host: whether a new item also waits for everyone to press Ready.
    SetReadyCheck {
        on: bool,
    },
    SetCanControl {
        participant_id: ParticipantId,
        allowed: bool,
    },
    Kick {
        participant_id: ParticipantId,
    },
    RotateInvite,
    RescanLibrary,
    /// End the current wait even though some participants are not ready.
    StartWithoutWaiting,
    /// Whether the room waits for this participant; it always does for a host. Holds until
    /// changed back or until they leave.
    SetWait {
        participant_id: ParticipantId,
        wait: bool,
    },
    /// Host: share one more folder of the server's machine (`path` as seen by the server).
    /// Without a name, the folder's own name is used.
    AddMediaFolder {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Host: stop sharing a folder.
    RemoveMediaFolder {
        name: String,
    },
}

/// What someone may do in the room beyond watching and talking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Right {
    /// Control playback and edit the playlist.
    Control,
    Host,
}

impl Action {
    /// The right it takes. No catch-all arm: a new action does not compile until its right
    /// is decided here.
    pub fn right(&self) -> Right {
        use Action::*;
        match self {
            Play { .. }
            | Pause { .. }
            | Seek { .. }
            | SetSpeed { .. }
            | PlaylistAdd { .. }
            | PlaylistRemove { .. }
            | PlaylistMove { .. }
            | PlaylistSelect { .. }
            | PlaylistShuffle
            | SetWatched { .. }
            | SetRepeat { .. }
            | StartWithoutWaiting
            | SetWait { .. } => Right::Control,

            SetControlMode { .. }
            | SetLagPolicy { .. }
            | SetReadyCheck { .. }
            | SetCanControl { .. }
            | Kick { .. }
            | RotateInvite
            | RescanLibrary
            | AddMediaFolder { .. }
            | RemoveMediaFolder { .. } => Right::Host,
        }
    }
}

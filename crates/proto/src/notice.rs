use serde::{Deserialize, Serialize};

use crate::ids::{ItemId, ParticipantId};
use crate::state::{ControlMode, LagPolicy, Repeat, Wait};

/// Structured notification; clients render the text themselves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum NoticeAction {
    Paused,
    Resumed,
    Seeked {
        /// Where the room was: what an undo goes back to.
        #[serde(default)]
        from_ms: u64,
        to_ms: u64,
    },
    SpeedChanged {
        speed: f64,
    },
    ItemChanged {
        item_id: ItemId,
    },
    PlaylistAdded {
        item_ids: Vec<ItemId>,
    },
    PlaylistRemoved {
        item_id: ItemId,
    },
    PlaylistMoved {
        item_id: ItemId,
    },
    PlaylistShuffled,
    RepeatChanged {
        repeat: Repeat,
    },
    Joined,
    Left,
    Kicked {
        participant_id: ParticipantId,
    },
    ControlModeChanged {
        mode: ControlMode,
    },
    LagPolicyChanged {
        policy: LagPolicy,
    },
    /// The room went back by `back_ms` to the participant who had fallen furthest behind.
    /// Only a 0.9.0 server does that and says so.
    WentBackFor {
        participant_id: ParticipantId,
        back_ms: u64,
    },
    /// The actor pressed Ready (or took it back) for the current item.
    ReadyChanged {
        ready: bool,
    },
    ReadyCheckChanged {
        on: bool,
    },
    CanControlChanged {
        participant_id: ParticipantId,
        allowed: bool,
    },
    /// The actor told the room to go on without waiting for them, or to wait again.
    WaitChanged {
        participant_id: ParticipantId,
        wait: bool,
    },
    /// Only to those who control the room: this participant has held it up again and again
    /// during the current item. They may tell it to go on without them.
    KeepsDelaying {
        participant_id: ParticipantId,
    },
    WaitStarted {
        wait: Wait,
    },
    WaitEnded,
    ItemSkipped {
        item_id: ItemId,
        reason: SkipReason,
    },
    DeliveryFellBack {
        participant_id: ParticipantId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SkipReason {
    FileMissing,
    AllFailed,
}

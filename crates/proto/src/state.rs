use serde::{Deserialize, Serialize};

use crate::ids::{ItemId, ParticipantId, ReqId, RoomId};
use crate::library::{Fingerprint, Subtitle};

/// Server-authoritative playback state (spec §6.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<ItemId>,
    pub position_ms: u64,
    pub at_server_ms: u64,
    /// Human intent.
    pub paused: bool,
    pub speed: f64,
    /// System block (waiting for participants).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<Hold>,
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Cause>,
}

impl PlaybackState {
    /// The video plays only when nobody paused it and the server is not holding the room.
    pub fn is_playing(&self) -> bool {
        !self.paused && self.hold.is_none()
    }

    /// Position the room should be at, at server time `now_server_ms`.
    pub fn expected_position_ms(&self, now_server_ms: u64) -> u64 {
        if !self.is_playing() {
            return self.position_ms;
        }
        let elapsed = now_server_ms.saturating_sub(self.at_server_ms) as f64;
        self.position_ms.saturating_add((elapsed * self.speed).round() as u64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub reason: HoldReason,
    pub waiting_for: Vec<ParticipantId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HoldReason {
    ItemStart,
    Stalled,
    /// Play was pressed while someone had taken their Ready back (room ready check on).
    /// Only servers before 0.7.0 hold for it; kept so that their messages still read.
    Resume,
}

impl HoldReason {
    /// Whether this hold waits for Ready (when [`ready_needed`]), not only for the players.
    pub fn wants_ready(self) -> bool {
        matches!(self, HoldReason::ItemStart | HoldReason::Resume)
    }
}

/// Which request produced a playback change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cause {
    pub participant_id: ParticipantId,
    pub req_id: ReqId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomState {
    pub room_id: RoomId,
    pub participants: Vec<Participant>,
    pub control_mode: ControlMode,
    #[serde(default)]
    pub lag_policy: LagPolicy,
    /// A new item starts only once everyone has also pressed Ready (host option).
    #[serde(default)]
    pub ready_check: bool,
    #[serde(default)]
    pub repeat: Repeat,
    pub settings: RoomSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomSettings {
    pub stall_hold_secs: u32,
    pub resume_buffer_secs: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    pub id: ParticipantId,
    pub nickname: String,
    pub is_host: bool,
    pub can_control: bool,
    pub connected: bool,
    pub status: MediaStatus,
    /// Pressed Ready for the current item; matters with [`RoomState::ready_check`].
    #[serde(default)]
    pub ready: bool,
}

impl Participant {
    /// Connected, with a player that has the item or is getting it: holds wait only for
    /// such participants. One rule for the server and the app.
    pub fn takes_part(&self) -> bool {
        self.connected
            && !matches!(self.status, MediaStatus::PlayerClosed | MediaStatus::Failed { .. })
    }
}

/// Whether a new item waits for Ready: with the room's ready check on and someone else in
/// the room to wait for (alone, loaded is enough). One rule for the server, the players'
/// messages and the app.
pub fn ready_needed<'a>(
    ready_check: bool,
    participants: impl IntoIterator<Item = &'a Participant>,
) -> bool {
    ready_check && participants.into_iter().filter(|p| p.connected).count() > 1
}

impl RoomState {
    /// See [`ready_needed`].
    pub fn ready_needed(&self) -> bool {
        ready_needed(self.ready_check, &self.participants)
    }
}

/// With [`LagPolicy::FollowSlowest`]: the room goes back to a participant this far behind.
/// Less, the participant closes alone; more, it waits for the room instead of catching up.
pub const FOLLOW_SLOWEST_MS: u64 = 1000;

/// What the room does about a participant who falls behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LagPolicy {
    /// The room plays on; the participant catches up by itself.
    #[default]
    CatchUpAlone,
    /// The room goes back to the slowest participant; the others slow down or jump back.
    FollowSlowest,
}

/// What comes after an item the room played to its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Repeat {
    /// The next item; after the last one the room stays paused at its end.
    #[default]
    Off,
    /// The next item; after the last one the first.
    All,
    /// The same item again.
    One,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlMode {
    Everyone,
    HostOnly,
    Selected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub item_id: ItemId,
    pub source: Source,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Fingerprint>,
    pub subtitles: Vec<Subtitle>,
    pub added_by: ParticipantId,
    /// The room played it to its end (or someone marked it so).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub watched: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Source {
    File { file_id: crate::ids::FileId },
    Url { url: String },
}

/// A participant's state for the current item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum MediaStatus {
    Loading,
    Ready {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    Stalled,
    Failed {
        message: String,
    },
    PlayerClosed,
}

/// How a participant gets the current item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Delivery {
    Download { bytes: u64, total: u64 },
    Stream,
    Local,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressEntry {
    pub participant_id: ParticipantId,
    pub item_id: ItemId,
    pub delivery: Delivery,
    /// The participant's last reported drift from the room position, in ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub from: ParticipantId,
    pub nickname: String,
    pub text: String,
    pub at_server_ms: u64,
}

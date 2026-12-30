use serde::{Deserialize, Serialize};

use crate::action::Right;
use crate::ids::{ItemId, ParticipantId, ReqId, RoomId, RunId};
use crate::library::{Fingerprint, Subtitle};

/// Server-authoritative playback state (spec §6.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackState {
    pub run: RunId,
    /// `None` only in [`Stage::Empty`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<ItemId>,
    pub stage: Stage,
    /// Where the item was at `at_server_ms`.
    pub position_ms: u64,
    pub at_server_ms: u64,
    pub speed: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Cause>,
}

impl PlaybackState {
    pub fn is_playing(&self) -> bool {
        self.stage == Stage::Playing
    }

    /// See [`Stage::wait`].
    pub fn wait(&self) -> Option<&Wait> {
        self.stage.wait()
    }

    /// See [`Stage::wants_to_play`].
    pub fn wants_to_play(&self) -> bool {
        self.stage.wants_to_play()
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

/// What the room is doing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Stage {
    /// No current item.
    Empty,
    /// The item stands still until those waited for are there.
    Waiting(Wait),
    Playing,
    Paused,
}

impl Stage {
    pub fn wait(&self) -> Option<&Wait> {
        match self {
            Stage::Waiting(wait) => Some(wait),
            Stage::Empty | Stage::Playing | Stage::Paused => None,
        }
    }

    /// Whether the item plays, or will once the wait is over.
    pub fn wants_to_play(&self) -> bool {
        match self {
            Stage::Playing => true,
            Stage::Waiting(wait) => wait.then_play,
            Stage::Empty | Stage::Paused => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    pub reason: WaitReason,
    pub waiting_for: Vec<ParticipantId>,
    /// Whether the item plays after the wait, or stays paused.
    pub then_play: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaitReason {
    /// The item has not played yet.
    ItemStart,
    /// Someone has been buffering for too long.
    Stalled,
}

impl WaitReason {
    /// Whether this wait is also for Ready (when [`ready_needed`]), not only for the players.
    pub fn wants_ready(self) -> bool {
        self == WaitReason::ItemStart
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
    pub status: PlayerReport,
    /// Pressed Ready for the current item; matters with [`RoomState::ready_check`].
    #[serde(default)]
    pub ready: bool,
    /// False: whoever controls the room told it to go on without them ([`Action::SetWait`]).
    ///
    /// [`Action::SetWait`]: crate::Action::SetWait
    pub waited_for: bool,
}

impl Participant {
    /// Connected, with a player that has the item or is getting it, and the room was not told
    /// to go on without them: it waits only for such participants. One rule for the server
    /// and the app.
    pub fn takes_part(&self) -> bool {
        self.waited_for && self.is_watching()
    }

    /// Connected, with a player that has the item or is getting it, waited for or not.
    pub fn is_watching(&self) -> bool {
        self.connected && !matches!(self.status, PlayerReport::Closed | PlayerReport::Failed { .. })
    }

    /// Whether they have the right, with the room in this mode. One rule for the server
    /// and the app.
    pub fn may(&self, right: Right, mode: ControlMode) -> bool {
        self.is_host
            || match (right, mode) {
                (Right::Host, _) | (Right::Control, ControlMode::HostOnly) => false,
                (Right::Control, ControlMode::Everyone) => true,
                (Right::Control, ControlMode::Selected) => self.can_control,
            }
    }
}

/// Whether a new item waits for Ready: with the room's ready check on and someone else in
/// the room to wait for (alone, loaded is enough). One rule for the server, the players'
/// messages and the app.
pub fn ready_needed<'a>(
    ready_check: bool,
    participants: impl IntoIterator<Item = &'a Participant>,
) -> bool {
    ready_check && participants.into_iter().filter(|p| p.connected && p.waited_for).count() > 1
}

impl RoomState {
    /// See [`ready_needed`].
    pub fn ready_needed(&self) -> bool {
        ready_needed(self.ready_check, &self.participants)
    }

    /// See [`Participant::may`]; nobody unknown may anything.
    pub fn allows(&self, pid: ParticipantId, right: Right) -> bool {
        self.participants.iter().any(|p| p.id == pid && p.may(right, self.control_mode))
    }
}

/// With [`LagPolicy::FollowSlowest`]: the room stops for a participant further behind than
/// this, who plays on to where it stopped. Less, the participant closes alone.
pub const FOLLOW_SLOWEST_MS: u64 = 1000;
/// Nobody waits for a participant further behind than this: their player jumps.
pub const MAX_WAITED_LAG_MS: u64 = 10_000;

/// What the room does about a participant who falls behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LagPolicy {
    /// The room plays on; the participant catches up by itself.
    #[default]
    CatchUpAlone,
    /// The room stops until the slowest participants have played on to where it stopped.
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

impl Source {
    /// The library file; `None`: it is a link.
    pub fn file_id(&self) -> Option<&crate::ids::FileId> {
        match self {
            Source::File { file_id } => Some(file_id),
            Source::Url { .. } => None,
        }
    }
}

/// What a participant's player is doing with the current item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum PlayerReport {
    Loading,
    Ready,
    /// It ran out of data while playing.
    Stalled,
    /// It stands at the end of the item.
    Ended,
    Failed {
        message: String,
    },
    /// There is no player.
    Closed,
}

impl PlayerReport {
    /// Whether the player has the item and can show where the room is.
    pub fn is_ready(&self) -> bool {
        matches!(self, PlayerReport::Ready | PlayerReport::Ended)
    }
}

/// All a client tells about itself, for one start of an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The start it is about: the server drops a report about another one.
    pub run: RunId,
    pub player: PlayerReport,
    /// Its user pressed Ready; matters with [`RoomState::ready_check`].
    pub ready: bool,
    /// What the player calls the item and how long it finds it. Only from those who may
    /// control the room, who can name an item for everyone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// How a participant gets the current item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Delivery {
    Download { bytes: u64, total: u64 },
    Stream,
    Local,
}

impl Delivery {
    /// How much of a download is there, in whole percent; `None` if nothing is being
    /// downloaded (any more). The numbers come from another participant, who may send any.
    pub fn download_percent(&self) -> Option<u8> {
        match self {
            Delivery::Download { bytes, total } if bytes < total => {
                u8::try_from(u128::from(*bytes) * 100 / u128::from(*total)).ok()
            }
            _ => None,
        }
    }
}

/// How the current item arrives at a client and how far from the room it plays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Telemetry {
    /// The start it is about: the server drops one about another.
    pub run: RunId,
    pub delivery: Delivery,
    /// The download failed, so the item is streamed instead. Said outright: the pings may
    /// miss that there ever was a download.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub download_failed: bool,
    /// Player position minus the room position, in ms, measured since the room last
    /// started, stopped or jumped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift_ms: Option<i64>,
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
}

//! Snapshot of the room that survives a server restart (spec §4.8).

use serde::{Deserialize, Serialize};
use sppy_proto::{ControlMode, Item, ItemId, LagPolicy, Repeat};

use super::{Room, RoomConfig, Stage};

pub const PERSISTED_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedState {
    pub version: u32,
    pub playlist: Vec<Item>,
    pub next_item_id: u64,
    pub current: Option<ItemId>,
    pub position_ms: u64,
    pub control_mode: ControlMode,
    /// Missing in files written before it existed.
    #[serde(default)]
    pub lag_policy: LagPolicy,
    #[serde(default)]
    pub ready_check: bool,
    #[serde(default)]
    pub repeat: Repeat,
}

impl Room {
    pub fn persisted(&self, now_ms: u64) -> PersistedState {
        PersistedState {
            version: PERSISTED_VERSION,
            playlist: self.playlist.clone(),
            next_item_id: self.next_item_id,
            current: self.item_id,
            position_ms: self.last_seen_position_ms(now_ms),
            control_mode: self.control_mode,
            lag_policy: self.lag_policy,
            ready_check: self.ready_check,
            repeat: self.repeat,
        }
    }

    /// Rebuild a room after a restart: same playlist, paused at the saved position, nobody in it.
    pub fn restore(config: RoomConfig, state: PersistedState) -> Room {
        let mut room = Room::new(config);
        let current = state.current.filter(|id| state.playlist.iter().any(|i| i.item_id == *id));
        room.playlist = state.playlist;
        room.next_item_id = state.next_item_id;
        // Participant ids are not saved, but the playlist says who added each item, and the
        // app opens a link it added itself without asking: nobody new may get such an id.
        room.next_participant_id =
            room.playlist.iter().map(|i| i.added_by.0.saturating_add(1)).max().unwrap_or(1).max(1);
        room.control_mode = state.control_mode;
        room.lag_policy = state.lag_policy;
        room.ready_check = state.ready_check;
        room.repeat = state.repeat;
        room.item_id = current;
        // A state saved before positions were bounded may hold anything.
        let limit = room.current_item().and_then(|i| i.duration_ms);
        room.position_ms = match current {
            Some(_) => state.position_ms.min(limit.unwrap_or(super::MAX_REPORTED_DURATION_MS)),
            None => 0,
        };
        room.stage = if current.is_some() { Stage::Paused } else { Stage::Empty };
        room
    }
}

//! A plain room for tests (feature `samples`). A test names only what matters to it and
//! takes the rest from here (`RoomState { ready_check: true, ..room(vec![]) }`), so a new
//! field is added in one place.

use crate::*;

/// A guest with no rights of their own, connected, whose player is loading the item.
pub fn participant(id: u64, nickname: &str) -> Participant {
    Participant {
        id: ParticipantId(id),
        nickname: nickname.into(),
        is_host: false,
        can_control: false,
        connected: true,
        status: PlayerReport::Loading,
        ready: false,
        waited_for: true,
    }
}

/// The main room, which everyone controls, with no ready check.
pub fn room(participants: Vec<Participant>) -> RoomState {
    RoomState {
        room_id: RoomId::main(),
        participants,
        control_mode: ControlMode::Everyone,
        lag_policy: LagPolicy::default(),
        ready_check: false,
        repeat: Repeat::Off,
        settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
    }
}

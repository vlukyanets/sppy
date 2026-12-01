//! A personal offset: my player runs this far ahead of the room (behind when negative), to
//! line up a copy with a shorter or longer intro, or to make up for a screen that shows
//! everything late.
//! Only my player and my reports are shifted; the room and everyone else are not.

use crate::controller::Target;

/// The largest offset either way: a long intro, not a different film.
pub const MAX_OFFSET_MS: i64 = 600_000;

/// Where my player should be while the room is at `room`. With a negative offset the
/// player waits at the start until the room is far enough in.
pub fn player_target(room: Target, offset_ms: i64) -> Target {
    match room.position_ms.checked_add_signed(clamp(offset_ms)) {
        Some(position_ms) => Target { position_ms, ..room },
        None => Target { position_ms: 0, playing: false, ..room },
    }
}

/// The room position that a position of my player stands for.
pub fn room_position(player_ms: u64, offset_ms: i64) -> u64 {
    player_ms.saturating_add_signed(-clamp(offset_ms))
}

fn clamp(offset_ms: i64) -> i64 {
    offset_ms.clamp(-MAX_OFFSET_MS, MAX_OFFSET_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(position_ms: u64) -> Target {
        Target { position_ms, playing: true, room_speed: 1.0 }
    }

    #[test]
    fn ahead_of_the_room_by_the_offset() {
        assert_eq!(player_target(room(10_000), 250), room(10_250));
        assert_eq!(player_target(room(10_000), -3_000), room(7_000));
        assert_eq!(player_target(room(10_000), 0), room(10_000));
    }

    /// The room has not reached the start of my copy yet: wait there, paused.
    #[test]
    fn behind_the_start_waits_at_the_start() {
        let t = player_target(room(1_000), -3_000);
        assert_eq!(t, Target { position_ms: 0, playing: false, room_speed: 1.0 });
    }

    #[test]
    fn my_positions_are_told_to_the_room_without_the_offset() {
        assert_eq!(room_position(10_250, 250), 10_000);
        assert_eq!(room_position(7_000, -3_000), 10_000);
        assert_eq!(room_position(100, 250), 0);
    }

    #[test]
    fn an_offset_beyond_the_limit_counts_as_the_limit() {
        assert_eq!(player_target(room(0), i64::MAX).position_ms, MAX_OFFSET_MS as u64);
        assert_eq!(room_position(0, i64::MIN), MAX_OFFSET_MS as u64);
    }
}

//! Pure synchronization logic for sppy: clock offset, drift control, echo filtering, a
//! personal offset. No I/O.

mod clock;
mod controller;
mod echo;
mod offset;
mod params;

pub use clock::ClockEstimator;
pub use controller::{Correction, DriftController, Observed, Target};
pub use echo::{Classified, EchoFilter, PendingOp, RawEvent, UserAction};
pub use offset::{MAX_OFFSET_MS, player_target, room_position};
pub use params::{
    CatchUp, MAX_SPEED_CORRECTION_RANGE, MIN_SPEED_CORRECTION_RANGE, MsField, Problem, SyncParams,
};

/// `a − b` of two times or positions: they come from the server, which may send any
/// number, so the difference stops at the ends of `i64` rather than overflowing.
pub fn difference_ms(a: u64, b: u64) -> i64 {
    let d = i128::from(a) - i128::from(b);
    d.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_difference_stops_at_the_ends() {
        assert_eq!(difference_ms(5, 7), -2);
        assert_eq!(difference_ms(1 << 63, 0), i64::MAX);
        assert_eq!(difference_ms(0, (1 << 63) + 1), i64::MIN);
        assert_eq!(difference_ms(u64::MAX, u64::MAX), 0);
    }
}

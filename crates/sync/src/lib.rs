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

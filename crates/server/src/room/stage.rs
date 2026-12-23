//! What the room is doing, as one value, and every way from one stage to another.

use sppy_proto::{HoldReason, ParticipantId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Stage {
    /// No current item.
    Empty,
    /// The item stands still until those in `waiting_for` are there; then it plays, or
    /// stays paused if someone paused it meanwhile.
    Waiting {
        reason: HoldReason,
        waiting_for: Vec<ParticipantId>,
        then_play: bool,
    },
    Playing,
    Paused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum StageEvent {
    /// An item became current; it starts once these are ready.
    Selected {
        waiting_for: Vec<ParticipantId>,
        play: bool,
    },
    /// The current item is gone, with none after it.
    Cleared,
    Play,
    Pause,
    /// These have been buffering for too long.
    Stalled(Vec<ParticipantId>),
    /// Nobody is left to wait for.
    WaitOver,
    /// The item ended and nothing comes after it.
    LastEnded,
}

impl Stage {
    pub(super) fn next(self, ev: StageEvent) -> Stage {
        use StageEvent as E;
        match (self, ev) {
            (_, E::Selected { waiting_for, play }) => {
                Stage::Waiting { reason: HoldReason::ItemStart, waiting_for, then_play: play }
            }
            (_, E::Cleared) | (Stage::Empty, _) => Stage::Empty,

            // Play and pause say only what comes after the wait.
            (Stage::Waiting { reason, waiting_for, .. }, E::Play) => {
                Stage::Waiting { reason, waiting_for, then_play: true }
            }
            (Stage::Waiting { reason, waiting_for, .. }, E::Pause) => {
                Stage::Waiting { reason, waiting_for, then_play: false }
            }
            (Stage::Waiting { then_play: true, .. }, E::WaitOver) => Stage::Playing,
            (Stage::Waiting { then_play: false, .. }, E::WaitOver) => Stage::Paused,
            (waiting @ Stage::Waiting { .. }, E::Stalled(_) | E::LastEnded) => waiting,

            (Stage::Playing, E::Pause | E::LastEnded) => Stage::Paused,
            (Stage::Playing, E::Stalled(waiting_for)) => {
                Stage::Waiting { reason: HoldReason::Stalled, waiting_for, then_play: true }
            }
            (Stage::Playing, E::Play | E::WaitOver) => Stage::Playing,

            (Stage::Paused, E::Play) => Stage::Playing,
            (Stage::Paused, E::Pause | E::Stalled(_) | E::WaitOver | E::LastEnded) => Stage::Paused,
        }
    }

    /// Whether the item plays, or will once the wait is over.
    pub(super) fn wants_to_play(&self) -> bool {
        matches!(self, Stage::Playing | Stage::Waiting { then_play: true, .. })
    }

    pub(super) fn is_waiting(&self) -> bool {
        matches!(self, Stage::Waiting { .. })
    }

    /// Whether the item waits to start, and has not played yet.
    pub(super) fn is_starting(&self) -> bool {
        matches!(self, Stage::Waiting { reason: HoldReason::ItemStart, .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P1: ParticipantId = ParticipantId(1);
    const P2: ParticipantId = ParticipantId(2);

    fn waiting(reason: HoldReason, then_play: bool) -> Stage {
        Stage::Waiting { reason, waiting_for: vec![P1], then_play }
    }

    #[test]
    fn every_stage_answers_every_event() {
        use HoldReason::{ItemStart, Stalled};
        use Stage::{Empty, Paused, Playing};
        use StageEvent as E;
        let stall = || E::Stalled(vec![P1]);
        let mut table = vec![
            (Empty, E::Play, Empty),
            (Empty, E::Pause, Empty),
            (Empty, stall(), Empty),
            (Empty, E::WaitOver, Empty),
            (Empty, E::LastEnded, Empty),
            (Playing, E::Play, Playing),
            (Playing, E::Pause, Paused),
            (Playing, stall(), waiting(Stalled, true)),
            (Playing, E::WaitOver, Playing),
            (Playing, E::LastEnded, Paused),
            (Paused, E::Play, Playing),
            (Paused, E::Pause, Paused),
            (Paused, stall(), Paused),
            (Paused, E::WaitOver, Paused),
            (Paused, E::LastEnded, Paused),
        ];
        for reason in [ItemStart, Stalled] {
            for then in [true, false] {
                let w = || waiting(reason, then);
                table.extend([
                    (w(), E::Play, waiting(reason, true)),
                    (w(), E::Pause, waiting(reason, false)),
                    (w(), stall(), w()),
                    (w(), E::WaitOver, if then { Playing } else { Paused }),
                    (w(), E::LastEnded, w()),
                ]);
            }
        }
        for from in [Empty, Playing, Paused, waiting(ItemStart, true), waiting(Stalled, false)] {
            for play in [true, false] {
                let to =
                    Stage::Waiting { reason: ItemStart, waiting_for: vec![P2], then_play: play };
                table.push((from.clone(), E::Selected { waiting_for: vec![P2], play }, to));
            }
            table.push((from, E::Cleared, Empty));
        }
        for (from, ev, to) in table {
            assert_eq!(from.clone().next(ev.clone()), to, "{from:?} on {ev:?}");
        }
    }
}

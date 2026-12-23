//! Every way the room goes from one [`Stage`] to another.

use sppy_proto::{ParticipantId, Stage, Wait, WaitReason};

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

pub(super) fn next(stage: Stage, ev: StageEvent) -> Stage {
    use StageEvent as E;
    match (stage, ev) {
        (_, E::Selected { waiting_for, play }) => {
            Stage::Waiting(Wait { reason: WaitReason::ItemStart, waiting_for, then_play: play })
        }
        (_, E::Cleared) | (Stage::Empty, _) => Stage::Empty,

        // Play and pause say only what comes after the wait.
        (Stage::Waiting(wait), E::Play) => Stage::Waiting(Wait { then_play: true, ..wait }),
        (Stage::Waiting(wait), E::Pause) => Stage::Waiting(Wait { then_play: false, ..wait }),
        (Stage::Waiting(wait), E::WaitOver) => {
            if wait.then_play {
                Stage::Playing
            } else {
                Stage::Paused
            }
        }
        (waiting @ Stage::Waiting(_), E::Stalled(_) | E::LastEnded) => waiting,

        (Stage::Playing, E::Pause | E::LastEnded) => Stage::Paused,
        (Stage::Playing, E::Stalled(waiting_for)) => {
            Stage::Waiting(Wait { reason: WaitReason::Stalled, waiting_for, then_play: true })
        }
        (Stage::Playing, E::Play | E::WaitOver) => Stage::Playing,

        (Stage::Paused, E::Play) => Stage::Playing,
        (Stage::Paused, E::Pause | E::Stalled(_) | E::WaitOver | E::LastEnded) => Stage::Paused,
    }
}

/// The same stage, no longer waiting for `pid`.
pub(super) fn without(stage: &mut Stage, pid: ParticipantId) {
    if let Stage::Waiting(wait) = stage {
        wait.waiting_for.retain(|p| *p != pid);
    }
}

/// Whether the item waits to start, and has not played yet.
pub(super) fn is_starting(stage: &Stage) -> bool {
    stage.wait().is_some_and(|w| w.reason == WaitReason::ItemStart)
}

#[cfg(test)]
mod tests {
    use super::*;

    const P1: ParticipantId = ParticipantId(1);
    const P2: ParticipantId = ParticipantId(2);

    fn waiting(reason: WaitReason, then_play: bool) -> Stage {
        Stage::Waiting(Wait { reason, waiting_for: vec![P1], then_play })
    }

    #[test]
    fn every_stage_answers_every_event() {
        use Stage::{Empty, Paused, Playing};
        use StageEvent as E;
        use WaitReason::{ItemStart, Stalled};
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
                let wait = Wait { reason: ItemStart, waiting_for: vec![P2], then_play: play };
                let to = Stage::Waiting(wait);
                table.push((from.clone(), E::Selected { waiting_for: vec![P2], play }, to));
            }
            table.push((from, E::Cleared, Empty));
        }
        for (from, ev, to) in table {
            assert_eq!(next(from.clone(), ev.clone()), to, "{from:?} on {ev:?}");
        }
    }
}

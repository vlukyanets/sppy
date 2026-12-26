//! With [`LagPolicy::FollowSlowest`]: the room stops for participants who are behind, until
//! they have played on to where it stopped.

use sppy_proto::{
    FOLLOW_SLOWEST_MS, LagPolicy, MAX_WAITED_LAG_MS, NoticeAction, ParticipantId, PlayerReport,
    Stage, WaitReason,
};

use super::{Effect, Room, StageEvent};

/// From the end of one stop to the next at least this long: a participant who lags all the
/// time (or says so) does not keep the room from playing.
pub(super) const BETWEEN_STOPS_MS: u64 = 5_000;
/// How long a laggard's client has to say that its player is not there yet. One that knows
/// nothing of this (0.9.0) jumps to the room and says nothing.
pub(super) const ANSWER_MS: u64 = 1_000;
/// How much longer than it should a laggard may take.
pub(super) const SPARE_MS: u64 = 5_000;
/// A lag told longer ago than this stops nobody: the player may have caught up since. A
/// client tells it with every ping (every 2 s), and the room looks four times a second.
pub(super) const LAG_IS_NEWS_MS: u64 = 1_000;

/// The current wait is for participants who were behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LagStop {
    /// Those whose client has not said yet that it is on its way.
    unanswered: Vec<ParticipantId>,
    answer_by_ms: u64,
    /// The room goes on by then, whoever is missing.
    over_at_ms: u64,
}

impl Room {
    /// Called every tick: stop for those far enough behind, but not too far. Only
    /// participants who are ready and measured their drift count; buffering ones are the
    /// stall wait's business.
    pub(super) fn stop_for_laggards(&mut self, now_ms: u64) -> Vec<Effect> {
        let lately =
            self.lag_stopped_at.is_some_and(|t| now_ms.saturating_sub(t) < BETWEEN_STOPS_MS);
        if self.lag_policy != LagPolicy::FollowSlowest || self.stage != Stage::Playing || lately {
            return Vec::new();
        }
        let mut laggards: Vec<(ParticipantId, u64)> = self
            .progress
            .values()
            .filter(|e| Some(e.item_id) == self.item_id)
            .filter(|e| {
                self.member(e.participant_id)
                    .and_then(|m| m.told_drift_at)
                    .is_some_and(|t| now_ms.saturating_sub(t) <= LAG_IS_NEWS_MS)
            })
            .filter(|e| {
                self.counts(e.participant_id)
                    && self
                        .member(e.participant_id)
                        .is_some_and(|m| m.info.status == PlayerReport::Ready)
            })
            .filter_map(|e| {
                let behind = e.drift_ms.filter(|d| *d < 0)?.unsigned_abs();
                (behind > FOLLOW_SLOWEST_MS && behind <= MAX_WAITED_LAG_MS)
                    .then_some((e.participant_id, behind))
            })
            .collect();
        let Some(furthest) = laggards.iter().map(|(_, behind)| *behind).max() else {
            return Vec::new();
        };
        laggards.sort();
        let laggards: Vec<ParticipantId> = laggards.into_iter().map(|(pid, _)| pid).collect();
        self.go(now_ms, StageEvent::Stalled(laggards.clone()));
        self.lag_stop = Some(LagStop {
            unanswered: laggards.clone(),
            answer_by_ms: now_ms.saturating_add(ANSWER_MS),
            over_at_ms: self.time_to_play(now_ms, furthest),
        });
        // Forgets the drifts, measured while the room played.
        self.playback_changed();
        self.cause = None;
        let mut effects = vec![self.broadcast_playback()];
        if let Some(wait) = self.stage.wait() {
            effects.push(Self::notice(None, NoticeAction::WaitStarted { wait: wait.clone() }));
        }
        effects.extend(laggards.into_iter().flat_map(|pid| self.delayed_by(pid)));
        effects
    }

    /// Called every tick: a laggard who does not answer is not waited for, nor is anyone
    /// for ever.
    pub(super) fn check_lag_stop(&mut self, now_ms: u64) -> Vec<Effect> {
        // Everyone has gone or closed the player: from now on it is a wait like any other,
        // for whoever is the first to come.
        if !self.watched() {
            self.lag_stop = None;
        }
        let Some(stop) = &mut self.lag_stop else { return Vec::new() };
        if now_ms < stop.over_at_ms {
            if now_ms < stop.answer_by_ms || stop.unanswered.is_empty() {
                return Vec::new();
            }
            stop.unanswered.clear();
            return self.reevaluate_wait(now_ms);
        }
        // Whoever is still missing jumps now. If their player has really stalled, that
        // counts from here: the time so far was theirs to catch up in.
        for since in self.stalled_since.values_mut() {
            *since = now_ms;
        }
        self.end_wait(now_ms)
    }

    /// `pid`'s client is not said to be on its way yet, but may still say so.
    pub(super) fn may_be_on_the_way(&self, pid: ParticipantId) -> bool {
        self.lag_stop.as_ref().is_some_and(|stop| stop.unanswered.contains(&pid))
    }

    /// `pid`'s client says that its player is not there yet: from now on it also says when
    /// it is.
    pub(super) fn on_the_way(&mut self, pid: ParticipantId) {
        if let Some(stop) = &mut self.lag_stop {
            stop.unanswered.retain(|p| *p != pid);
        }
    }

    /// Someone moved the stop, or changed the speed: there may be as much to play as at
    /// most, whoever has more jumps.
    pub(super) fn lag_stop_moved(&mut self, now_ms: u64) {
        let over_at_ms = self.time_to_play(now_ms, MAX_WAITED_LAG_MS);
        if let Some(stop) = &mut self.lag_stop {
            stop.over_at_ms = over_at_ms;
        }
    }

    /// The stage may be another one now.
    pub(super) fn lag_stop_left(&mut self, now_ms: u64) {
        let waits = self.stage.wait().is_some_and(|w| w.reason == WaitReason::Stalled);
        if !waits && self.lag_stop.take().is_some() {
            self.lag_stopped_at = Some(now_ms);
        }
    }

    /// When a player that starts now has played `ms`, with some time to spare.
    fn time_to_play(&self, now_ms: u64, ms: u64) -> u64 {
        now_ms.saturating_add((ms as f64 / self.speed) as u64).saturating_add(SPARE_MS)
    }
}

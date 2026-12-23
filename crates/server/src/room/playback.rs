//! Playback commands: play, pause, seek, speed (spec §6.1).

use sppy_proto::{
    Cause, ErrorCode, FOLLOW_SLOWEST_MS, LagPolicy, NoticeAction, ParticipantId, PlayerReport,
    ReqId, ServerMsg,
};

use super::{Effect, MAX_REPORTED_DURATION_MS, Room, Stage, StageEvent, stage};

const MIN_SPEED: f64 = 0.25;
/// The room goes back by at most this much at a time for a participant behind...
pub(super) const MAX_GO_BACK_MS: u64 = 5_000;
/// ...and at most this often.
pub(super) const GO_BACK_EVERY_MS: u64 = 5_000;
/// A reported lag beyond this is not believed.
const MAX_PLAUSIBLE_LAG_MS: i64 = 60_000;
const MAX_SPEED: f64 = 4.0;

pub(super) enum PlaybackCmd {
    Play(Option<u64>),
    Pause(Option<u64>),
    Seek(u64),
    SetSpeed(f64),
}

impl Room {
    pub(super) fn playback_command(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        req_id: ReqId,
        cmd: PlaybackCmd,
    ) -> Vec<Effect> {
        if self.item_id.is_none() {
            return self.denied(pid, req_id, ErrorCode::InvalidRequest);
        }
        if let PlaybackCmd::SetSpeed(speed) = cmd
            && !(MIN_SPEED..=MAX_SPEED).contains(&speed)
        {
            return self.denied(pid, req_id, ErrorCode::InvalidRequest);
        }
        let current = self.expected_position_ms(now_ms);
        let action = match cmd {
            PlaybackCmd::Play(pos) => {
                self.rebase(now_ms, pos.unwrap_or(current));
                self.go(now_ms, StageEvent::Play);
                NoticeAction::Resumed
            }
            PlaybackCmd::Pause(pos) => {
                self.rebase(now_ms, pos.unwrap_or(current));
                self.go(now_ms, StageEvent::Pause);
                NoticeAction::Paused
            }
            PlaybackCmd::Seek(pos) => {
                self.rebase(now_ms, pos);
                NoticeAction::Seeked { from_ms: current, to_ms: self.position_ms }
            }
            PlaybackCmd::SetSpeed(speed) => {
                self.rebase(now_ms, current);
                self.speed = speed;
                NoticeAction::SpeedChanged { speed }
            }
        };
        self.playback_changed();
        self.cause = Some(Cause { participant_id: pid, req_id });
        vec![self.broadcast_playback(), Self::notice(Some(pid), action), Effect::Persist]
    }

    /// With [`LagPolicy::FollowSlowest`]: go back to the participant furthest behind, if
    /// they are more than [`FOLLOW_SLOWEST_MS`] behind. Only participants who are ready
    /// and measured their drift count; buffering ones are the stall wait's business.
    pub(super) fn follow_slowest(&mut self, now_ms: u64) -> Vec<Effect> {
        if self.lag_policy != LagPolicy::FollowSlowest
            || !(self.stage == Stage::Playing)
            || self.item_id.is_none()
        {
            return Vec::new();
        }
        let slowest = self
            .progress
            .values()
            .filter(|e| Some(e.item_id) == self.item_id)
            .filter(|e| {
                self.counts(e.participant_id)
                    && self
                        .member(e.participant_id)
                        .is_some_and(|m| m.info.status == PlayerReport::Ready)
            })
            .filter_map(|e| e.drift_ms.map(|d| (e.participant_id, d)))
            // An hour behind is no lag: a player that far off jumps, or buffers. Anyone
            // can report a lag, so such reports would rewind the room at will.
            .filter(|&(_, d)| d >= -MAX_PLAUSIBLE_LAG_MS)
            .min_by_key(|&(_, d)| d);
        let Some((pid, drift)) = slowest else { return Vec::new() };
        let back_ms = drift.unsigned_abs().min(MAX_GO_BACK_MS);
        let recently =
            self.went_back_at.is_some_and(|t| now_ms.saturating_sub(t) < GO_BACK_EVERY_MS);
        if drift >= 0 || back_ms <= FOLLOW_SLOWEST_MS || recently {
            return Vec::new();
        }
        self.went_back_at = Some(now_ms);
        let position = self.expected_position_ms(now_ms).saturating_sub(back_ms);
        self.rebase(now_ms, position);
        // Forgets the drifts measured against the old position.
        self.playback_changed();
        self.cause = None;
        let mut effects = vec![
            self.broadcast_playback(),
            Self::notice(None, NoticeAction::WentBackFor { participant_id: pid, back_ms }),
        ];
        effects.extend(self.delayed_by(pid));
        effects
    }

    /// Set `P` at `T = now`, clamped to the current item's known duration.
    pub(super) fn rebase(&mut self, now_ms: u64, position_ms: u64) {
        let limit = self.position_limit(now_ms);
        self.position_ms = position_ms.min(limit);
        self.at_server_ms = now_ms;
    }

    /// How far the current item reaches: its known duration; without one a day (the
    /// longest length the room believes), or as far as the room has really played (a
    /// stream may run longer).
    pub(super) fn position_limit(&self, now_ms: u64) -> u64 {
        match self.current_item().and_then(|i| i.duration_ms) {
            Some(duration) => duration,
            None => MAX_REPORTED_DURATION_MS.max(self.expected_position_ms(now_ms)),
        }
    }

    /// The only way from one stage to another: the position goes on from where it is now.
    pub(super) fn go(&mut self, now_ms: u64, ev: StageEvent) {
        self.position_ms = self.expected_position_ms(now_ms);
        self.at_server_ms = now_ms;
        self.stage = stage::next(std::mem::replace(&mut self.stage, Stage::Empty), ev);
    }

    pub(super) fn broadcast_playback(&self) -> Effect {
        Effect::Broadcast { msg: ServerMsg::Playback(self.playback()) }
    }

    #[cfg(test)]
    pub(crate) fn test_set_current(&mut self, item: sppy_proto::Item) {
        self.item_id = Some(item.item_id);
        self.stage = Stage::Paused;
        self.playlist.push(item);
    }

    #[cfg(test)]
    pub(crate) fn test_set_wait(&mut self, wait: Option<(sppy_proto::WaitReason, ParticipantId)>) {
        let then_play = self.stage.wants_to_play();
        self.stage = match wait {
            Some((reason, pid)) => {
                Stage::Waiting(sppy_proto::Wait { reason, waiting_for: vec![pid], then_play })
            }
            None if then_play => Stage::Playing,
            None => Stage::Paused,
        };
    }
}

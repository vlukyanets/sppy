//! Playback commands: play, pause, seek, speed (spec §6.1).

use sppy_proto::{
    Cause, ErrorCode, FOLLOW_SLOWEST_MS, LagPolicy, MediaStatus, NoticeAction, ParticipantId,
    ReqId, ServerMsg,
};

use super::{Effect, MAX_REPORTED_DURATION_MS, Room, Stage, StageEvent};

const MIN_SPEED: f64 = 0.25;
/// The room goes back by at most this much at a time for a participant behind...
pub(super) const MAX_GO_BACK_MS: u64 = 5_000;
/// ...and at most this often.
pub(super) const GO_BACK_EVERY_MS: u64 = 5_000;
/// A reported lag beyond this is not believed.
const MAX_PLAUSIBLE_LAG_MS: i64 = 60_000;
const MAX_SPEED: f64 = 4.0;
/// A pause or play says where its player is, a little off the room: less than this back is
/// no jump, and a player at its end would not report the end again after it.
const NO_JUMP_MS: u64 = 1_000;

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
        if !self.can_control(pid) {
            return self.denied(pid, req_id, ErrorCode::NotPermitted);
        }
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
        // Back before the end, whoever had reached it has it ahead of them again.
        if self.position_ms.saturating_add(NO_JUMP_MS) < current {
            self.ended.clear();
        }
        self.playback_changed();
        self.cause = Some(Cause { participant_id: pid, req_id });
        vec![self.broadcast_playback(), Self::notice(Some(pid), action), Effect::Persist]
    }

    /// With [`LagPolicy::FollowSlowest`]: go back to the participant furthest behind, if
    /// they are more than [`FOLLOW_SLOWEST_MS`] behind. Only participants who are ready
    /// and measured their drift count; buffering ones are the stall hold's business.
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
                self.is_active(e.participant_id)
                    && self
                        .member(e.participant_id)
                        .is_some_and(|m| matches!(m.info.status, MediaStatus::Ready { .. }))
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
        vec![
            self.broadcast_playback(),
            Self::notice(None, NoticeAction::WentBackFor { participant_id: pid, back_ms }),
        ]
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
    fn position_limit(&self, now_ms: u64) -> u64 {
        match self.current_item().and_then(|i| i.duration_ms) {
            Some(duration) => duration,
            None => MAX_REPORTED_DURATION_MS.max(self.expected_position_ms(now_ms)),
        }
    }

    /// The only way from one stage to another: the position goes on from where it is now.
    pub(super) fn go(&mut self, now_ms: u64, ev: StageEvent) {
        self.position_ms = self.expected_position_ms(now_ms);
        self.at_server_ms = now_ms;
        self.stage = std::mem::replace(&mut self.stage, Stage::Empty).next(ev);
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
    pub(crate) fn test_set_hold(&mut self, hold: Option<sppy_proto::Hold>) {
        let then_play = self.stage.wants_to_play();
        self.stage = match hold {
            Some(h) => Stage::Waiting { reason: h.reason, waiting_for: h.waiting_for, then_play },
            None if then_play => Stage::Playing,
            None => Stage::Paused,
        };
    }
}

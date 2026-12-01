//! Playback commands: play, pause, seek, speed (spec §6.1).

use sppy_proto::{
    Cause, ErrorCode, FOLLOW_SLOWEST_MS, Hold, HoldReason, LagPolicy, MediaStatus, NoticeAction,
    ParticipantId, ReqId, ServerMsg,
};

use super::{Effect, Room};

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
        if !self.can_control(pid) {
            return self.denied(pid, req_id, ErrorCode::NotPermitted);
        }
        if self.playback.item_id.is_none() {
            return self.denied(pid, req_id, ErrorCode::InvalidRequest);
        }
        if let PlaybackCmd::SetSpeed(speed) = cmd
            && !(MIN_SPEED..=MAX_SPEED).contains(&speed)
        {
            return self.denied(pid, req_id, ErrorCode::InvalidRequest);
        }
        let current = self.playback.expected_position_ms(now_ms);
        let mut ready_changed = false;
        let action = match cmd {
            PlaybackCmd::Play(pos) => {
                self.rebase(now_ms, pos.unwrap_or(current));
                self.playback.paused = false;
                ready_changed = self.wait_for_ready(pid);
                NoticeAction::Resumed
            }
            PlaybackCmd::Pause(pos) => {
                self.rebase(now_ms, pos.unwrap_or(current));
                self.playback.paused = true;
                // Paused again: nothing to wait for any more.
                if self.playback.hold.as_ref().is_some_and(|h| h.reason == HoldReason::Resume) {
                    self.playback.hold = None;
                }
                NoticeAction::Paused
            }
            PlaybackCmd::Seek(pos) => {
                self.rebase(now_ms, pos);
                NoticeAction::Seeked { from_ms: current, to_ms: self.playback.position_ms }
            }
            PlaybackCmd::SetSpeed(speed) => {
                self.rebase(now_ms, current);
                self.playback.speed = speed;
                NoticeAction::SpeedChanged { speed }
            }
        };
        self.playback_changed();
        self.playback.cause = Some(Cause { participant_id: pid, req_id });
        let mut effects = Vec::new();
        if ready_changed {
            effects.push(self.broadcast_room());
        }
        effects.extend([
            self.broadcast_playback(),
            Self::notice(Some(pid), action),
            Effect::Persist,
        ]);
        effects
    }

    /// With the ready check, a resume (not the start of an item, which has its own hold):
    /// whoever presses Play is ready, and the room does not go on without those who took
    /// their Ready back (a `Resume` hold until they tick it again). Whether the presser's
    /// Ready changed.
    fn wait_for_ready(&mut self, pid: ParticipantId) -> bool {
        let members = self.members.iter().map(|m| &m.info);
        if !sppy_proto::ready_needed(self.ready_check, members) || self.playback.hold.is_some() {
            return false;
        }
        let changed =
            self.member_mut(pid).is_some_and(|m| !std::mem::replace(&mut m.info.ready, true));
        let away: Vec<ParticipantId> = self
            .active_ids()
            .into_iter()
            .filter(|id| self.member(*id).is_some_and(|m| !m.info.ready))
            .collect();
        if !away.is_empty() {
            self.playback.hold = Some(Hold { reason: HoldReason::Resume, waiting_for: away });
        }
        changed
    }

    /// With [`LagPolicy::FollowSlowest`]: go back to the participant furthest behind, if
    /// they are more than [`FOLLOW_SLOWEST_MS`] behind. Only participants who are ready
    /// and measured their drift count; buffering ones are the stall hold's business.
    pub(super) fn follow_slowest(&mut self, now_ms: u64) -> Vec<Effect> {
        if self.lag_policy != LagPolicy::FollowSlowest
            || !self.playback.is_playing()
            || self.playback.item_id.is_none()
        {
            return Vec::new();
        }
        let slowest = self
            .progress
            .values()
            .filter(|e| Some(e.item_id) == self.playback.item_id)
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
        let position = self.playback.expected_position_ms(now_ms).saturating_sub(back_ms);
        self.rebase(now_ms, position);
        // Forgets the drifts measured against the old position.
        self.playback_changed();
        self.playback.cause = None;
        vec![
            self.broadcast_playback(),
            Self::notice(None, NoticeAction::WentBackFor { participant_id: pid, back_ms }),
        ]
    }

    /// Set `P` at `T = now`, clamped to the current item's known duration.
    pub(super) fn rebase(&mut self, now_ms: u64, position_ms: u64) {
        let limit = self.current_item().and_then(|i| i.duration_ms).unwrap_or(u64::MAX);
        self.playback.position_ms = position_ms.min(limit);
        self.playback.at_server_ms = now_ms;
    }

    pub(super) fn broadcast_playback(&self) -> Effect {
        Effect::Broadcast { msg: ServerMsg::Playback(self.playback.clone()) }
    }

    #[cfg(test)]
    pub(crate) fn test_set_current(&mut self, item: sppy_proto::Item) {
        self.playback.item_id = Some(item.item_id);
        self.playlist.push(item);
    }

    #[cfg(test)]
    pub(crate) fn test_set_hold(&mut self, hold: Option<sppy_proto::Hold>) {
        self.playback.hold = hold;
    }
}

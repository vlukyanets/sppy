//! Playback commands: play, pause, seek, speed (spec §6.1).

use sppy_proto::{Cause, ErrorCode, NoticeAction, ParticipantId, ReqId, ServerMsg};

use super::{Effect, MAX_REPORTED_DURATION_MS, Room, Stage, StageEvent, stage};

const MIN_SPEED: f64 = 0.25;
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
        let speed_before = self.speed;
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
        if self.position_ms != current || self.speed != speed_before {
            self.lag_stop_moved(now_ms);
        }
        self.playback_changed();
        self.cause = Some(Cause { participant_id: pid, req_id });
        vec![self.broadcast_playback(), Self::notice(Some(pid), action), Effect::Persist]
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
        self.lag_stop_left(now_ms);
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

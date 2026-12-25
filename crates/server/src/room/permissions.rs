//! Control rights, control modes and host-only administration (spec §4.4).

use sppy_proto::{
    CloseReason, ControlMode, ErrorCode, LagPolicy, NoticeAction, ParticipantId, ReqId, Right,
};

use super::{Effect, Room};

impl Room {
    /// Whether `pid` may control playback and edit the playlist.
    pub fn can_control(&self, pid: ParticipantId) -> bool {
        self.has(pid, Right::Control)
    }

    pub(super) fn set_control_mode(
        &mut self,
        pid: ParticipantId,
        mode: ControlMode,
    ) -> Vec<Effect> {
        self.control_mode = mode;
        vec![
            self.broadcast_room(),
            Self::notice(Some(pid), NoticeAction::ControlModeChanged { mode }),
            Effect::Persist,
        ]
    }

    pub(super) fn set_lag_policy(&mut self, pid: ParticipantId, policy: LagPolicy) -> Vec<Effect> {
        self.lag_policy = policy;
        vec![
            self.broadcast_room(),
            Self::notice(Some(pid), NoticeAction::LagPolicyChanged { policy }),
            Effect::Persist,
        ]
    }

    pub(super) fn set_ready_check(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        on: bool,
    ) -> Vec<Effect> {
        self.ready_check = on;
        let mut effects = vec![
            self.broadcast_room(),
            Self::notice(Some(pid), NoticeAction::ReadyCheckChanged { on }),
            Effect::Persist,
        ];
        // Turned off, a start that waited only for Ready can go.
        effects.extend(self.reevaluate_wait(now_ms));
        effects
    }

    pub(super) fn set_can_control(
        &mut self,
        pid: ParticipantId,
        req_id: ReqId,
        target: ParticipantId,
        allowed: bool,
    ) -> Vec<Effect> {
        let Some(m) = self.member_mut(target) else {
            return self.denied(pid, req_id, ErrorCode::InvalidRequest);
        };
        m.info.can_control = allowed;
        vec![
            self.broadcast_room(),
            Self::notice(
                Some(pid),
                NoticeAction::CanControlChanged { participant_id: target, allowed },
            ),
        ]
    }

    pub(super) fn kick(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        req_id: ReqId,
        target: ParticipantId,
    ) -> Vec<Effect> {
        if target == pid || !self.remove_member(target) {
            return self.denied(pid, req_id, ErrorCode::InvalidRequest);
        }
        let mut effects = vec![
            Effect::Close { to: target, reason: CloseReason::Kicked },
            Self::notice(Some(pid), NoticeAction::Kicked { participant_id: target }),
            self.broadcast_room(),
        ];
        effects.extend(self.go_on_with_the_others(now_ms));
        effects
    }
}

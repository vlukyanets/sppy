//! What a participant may ask for: every request passes here before anything acts on it.

use sppy_proto::{Action, ErrorCode, ParticipantId, Right};

use super::Room;

impl Room {
    /// Whether `pid` may have `action` done now: within its limits, and with the right to.
    pub(crate) fn admit(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        action: &Action,
    ) -> Result<(), ErrorCode> {
        if !self.within_limits(now_ms, pid, action) {
            return Err(ErrorCode::TooManyRequests);
        }
        let right = action.right();
        if self.has(pid, right) {
            return Ok(());
        }
        Err(match right {
            Right::Control => ErrorCode::NotPermitted,
            Right::Host => ErrorCode::NotHost,
        })
    }

    /// Whether `pid` has the right in the room as it is now.
    pub(super) fn has(&self, pid: ParticipantId, right: Right) -> bool {
        self.member(pid).is_some_and(|m| m.info.may(right, self.control_mode))
    }

    fn within_limits(&mut self, now_ms: u64, pid: ParticipantId, action: &Action) -> bool {
        use Action::*;
        let Some(m) = self.member_mut(pid) else { return false };
        match action {
            PlaylistAdd { .. }
            | PlaylistRemove { .. }
            | PlaylistMove { .. }
            | PlaylistSelect { .. }
            | PlaylistShuffle
            | SetWatched { .. }
            | SetRepeat { .. }
            | SetWait { .. } => m.change_rate.try_take(now_ms),
            RotateInvite | AddMediaFolder { .. } | RemoveMediaFolder { .. } => {
                m.server_change_rate.try_take(now_ms)
            }
            Play { .. } | Pause { .. } | Seek { .. } | SetSpeed { .. } | StartWithoutWaiting => {
                m.playback_rate.try_take(now_ms)
            }
            // The connection's own limit on messages covers the rest of what only hosts may do.
            SetControlMode { .. }
            | SetLagPolicy { .. }
            | SetReadyCheck { .. }
            | SetCanControl { .. }
            | Kick { .. }
            | RescanLibrary => true,
        }
    }
}

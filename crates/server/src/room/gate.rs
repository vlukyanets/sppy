//! What a participant may ask for: every request passes here before anything acts on it.

use sppy_proto::{ClientMsg, ErrorCode, ParticipantId};

use super::Room;

/// Who may send a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Right {
    /// It speaks only for its sender.
    Anyone,
    /// Those who may control playback and edit the playlist.
    Control,
    Host,
}

/// The right each message takes. No catch-all arm: a new message does not compile until
/// its right is decided here.
pub(crate) fn right(msg: &ClientMsg) -> Right {
    use ClientMsg::*;
    match msg {
        Hello { .. }
        | Ping { .. }
        | Bye
        | SetStatus { .. }
        | Progress { .. }
        | ItemEnded { .. }
        | SetReady { .. }
        | Chat { .. } => Right::Anyone,

        Play { .. }
        | Pause { .. }
        | Seek { .. }
        | SetSpeed { .. }
        | PlaylistAdd { .. }
        | PlaylistRemove { .. }
        | PlaylistMove { .. }
        | PlaylistSelect { .. }
        | PlaylistShuffle { .. }
        | SetWatched { .. }
        | SetRepeat { .. } => Right::Control,

        SetControlMode { .. }
        | SetLagPolicy { .. }
        | SetReadyCheck { .. }
        | SetCanControl { .. }
        | Kick { .. }
        | StartWithoutWaiting { .. }
        | RotateInvite { .. }
        | RescanLibrary { .. }
        | AddMediaFolder { .. }
        | RemoveMediaFolder { .. } => Right::Host,
    }
}

impl Room {
    /// Whether `pid` may have `msg` acted on now: within its limits, and with the right to.
    pub(crate) fn admit(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        msg: &ClientMsg,
    ) -> Result<(), ErrorCode> {
        if !self.within_limits(now_ms, pid, msg) {
            return Err(ErrorCode::TooManyRequests);
        }
        match right(msg) {
            Right::Control if !self.can_control(pid) => Err(ErrorCode::NotPermitted),
            Right::Host if !self.is_host(pid) => Err(ErrorCode::NotHost),
            Right::Anyone | Right::Control | Right::Host => Ok(()),
        }
    }

    fn within_limits(&mut self, now_ms: u64, pid: ParticipantId, msg: &ClientMsg) -> bool {
        use ClientMsg::*;
        let Some(m) = self.member_mut(pid) else { return false };
        match msg {
            PlaylistAdd { .. }
            | PlaylistRemove { .. }
            | PlaylistMove { .. }
            | PlaylistSelect { .. }
            | PlaylistShuffle { .. }
            | SetWatched { .. }
            | SetRepeat { .. }
            | SetReady { .. } => m.change_rate.try_take(now_ms),
            Play { .. } | Pause { .. } | Seek { .. } | SetSpeed { .. } => {
                m.playback_rate.try_take(now_ms)
            }
            Chat { .. } => m.chat_rate.try_take(now_ms),
            // The connection's own limit on messages covers the rest.
            _ => true,
        }
    }
}

//! Who keeps holding the room up. The room draws no conclusion of its own: whoever controls
//! it is told, and may tell it to go on without them.

use sppy_proto::{Event, NoticeAction, ParticipantId, ServerMsg};

use super::stage::is_starting;
use super::{Effect, Room};

/// The delays by one participant during one item after which those in control are told.
pub(super) const DELAYS_BEFORE_HINT: u32 = 3;

/// The last one a start waits for.
#[derive(Debug, Clone, Copy)]
pub(super) struct LastOne {
    pid: ParticipantId,
    since_ms: u64,
    counted: bool,
}

impl Room {
    /// The room stopped or went back because of `pid`.
    pub(super) fn delayed_by(&mut self, pid: ParticipantId) -> Vec<Effect> {
        // A host is always waited for: there is nothing to suggest.
        let Some(m) = self.member_mut(pid).filter(|m| !m.info.is_host) else { return Vec::new() };
        m.delays += 1;
        if m.delays < DELAYS_BEFORE_HINT || m.delays_told {
            return Vec::new();
        }
        let action = NoticeAction::KeepsDelaying { participant_id: pid };
        let told: Vec<Effect> = self
            .members
            .iter()
            .filter(|m| m.info.connected)
            .map(|m| m.info.id)
            .filter(|to| *to != pid && self.can_control(*to))
            .map(|to| Effect::Send {
                to,
                msg: ServerMsg::Event(Event::Notice { actor: None, action: action.clone() }),
            })
            .collect();
        // With nobody there to hear it, it is said at the next delay.
        if let Some(m) = self.member_mut(pid) {
            m.delays_told = !told.is_empty();
        }
        told
    }

    /// Called every tick. A start is a delay by whoever alone it waits for, once that takes
    /// longer than a stall may: while there are several, the item is slow for everyone.
    pub(super) fn check_slow_start(&mut self, now_ms: u64) -> Vec<Effect> {
        let limit_ms = u64::from(self.config.settings.stall_hold_secs) * 1000;
        let alone = match self.holding_up()[..] {
            [pid] if limit_ms > 0 && is_starting(&self.stage) => pid,
            _ => {
                // Counted, this start stays so, whoever joins it or drops out for a moment.
                self.last_one = self.last_one.filter(|l| l.counted && is_starting(&self.stage));
                return Vec::new();
            }
        };
        let fresh = LastOne { pid: alone, since_ms: now_ms, counted: false };
        let last = self.last_one.get_or_insert(fresh);
        if last.counted {
            return Vec::new();
        }
        if last.pid != alone {
            *last = fresh;
        }
        if now_ms.saturating_sub(last.since_ms) < limit_ms {
            return Vec::new();
        }
        last.counted = true;
        self.delayed_by(alone)
    }

    /// Another item, or the same from the start: everyone begins anew.
    pub(super) fn forget_delays(&mut self) {
        self.last_one = None;
        for m in &mut self.members {
            m.delays = 0;
            m.counted_stall = None;
            m.delays_told = false;
        }
    }
}

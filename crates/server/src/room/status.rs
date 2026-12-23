//! Participant statuses, holds, end of item, delivery progress and chat (spec §4.5, §6.4).

use sppy_proto::{
    ChatMessage, Delivery, Event, ItemId, MediaStatus, NoticeAction, ParticipantId, ProgressEntry,
    Repeat, ReqId, ServerMsg, SkipReason, Source, Stage, Wait, WaitReason,
};

use super::stage::is_starting;
use super::{Effect, Room, StageEvent};

const CHAT_HISTORY: usize = 50;
const MAX_CHAT_CHARS: usize = 500;
const PROGRESS_INTERVAL_MS: u64 = 1000;
/// `ItemEnded` is accepted only this close to the known duration.
/// Without a duration of its own, the server moves on this long after the largest
/// reported end even if not every player has reported reaching it.
const LATE_END_MS: u64 = 10_000;
/// With an unknown duration, `ItemEnded` before this position is a stale report.
const MIN_PLAYED_MS: u64 = 3000;

/// A player's report, as everyone is shown it: texts one short line, a length of ages none.
fn bounded(status: MediaStatus) -> MediaStatus {
    use super::{MAX_REPORTED_CHARS, MAX_REPORTED_DURATION_MS};
    use sppy_common::text::one_line;
    match status {
        MediaStatus::Failed { message } => {
            MediaStatus::Failed { message: one_line(&message, MAX_REPORTED_CHARS) }
        }
        MediaStatus::Ready { duration_ms, title } => MediaStatus::Ready {
            duration_ms: duration_ms.filter(|d| *d <= MAX_REPORTED_DURATION_MS),
            title: title.map(|t| one_line(&t, MAX_REPORTED_CHARS)).filter(|t| !t.is_empty()),
        },
        other => other,
    }
}

impl Room {
    pub(super) fn set_status(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        item_id: ItemId,
        status: MediaStatus,
    ) -> Vec<Effect> {
        if self.item_id != Some(item_id) {
            return Vec::new();
        }
        let mut status = bounded(status);
        // Only a link's title is the player's to tell: a library file has its own, and
        // the player names it after its URL, which carries the participant's token.
        let is_link = self
            .playlist
            .iter()
            .any(|i| i.item_id == item_id && matches!(i.source, Source::Url { .. }));
        // And only whoever may control tells anything about an item: a guest could name it
        // for everyone, or make it hours long.
        let in_control = self.can_control(pid);
        if let MediaStatus::Ready { title, duration_ms } = &mut status {
            if !is_link || !in_control {
                *title = None;
            }
            if !in_control {
                *duration_ms = None;
            }
        }
        let counted_before = self.counts(pid);
        let Some(m) = self.member_mut(pid) else {
            return Vec::new();
        };
        if m.info.status == status {
            return Vec::new();
        }
        m.info.status = status.clone();
        // Opened again (reloaded, restarted), its player may find the item longer.
        if !matches!(status, MediaStatus::Ready { .. }) {
            m.lengthened = None;
        }
        let joined_the_start = !counted_before && self.counts(pid) && self.join_item_start(pid);
        match status {
            MediaStatus::Stalled => {
                self.stalled_since.entry(pid).or_insert(now_ms);
            }
            _ => {
                self.stalled_since.remove(&pid);
            }
        }
        let server_knows = self.playlist.iter().find(|i| i.item_id == item_id).is_some_and(|i| {
            matches!(&i.source, Source::File { file_id }
                if self.catalog.get(file_id).is_some_and(|f| f.duration_ms.is_some()))
        });
        // Each change goes to everyone: a participant lengthens an item once each time its
        // player opens it, however often (or however craftily) the player reports.
        let lengthened_already = self.member(pid).is_some_and(|m| m.lengthened == Some(item_id));
        let mut lengthened = false;
        if let MediaStatus::Ready { duration_ms, title } = &status
            && let Some(item) = self.playlist.iter_mut().find(|i| i.item_id == item_id)
        {
            // Players' reports only when the server could not read the file; the largest
            // one, so that one participant cannot shorten the item for everyone.
            if !server_knows
                && !lengthened_already
                && duration_ms.is_some()
                && *duration_ms > item.duration_ms
            {
                item.duration_ms = *duration_ms;
                lengthened = true;
            }
            let mut titled = false;
            if let (Source::Url { url }, Some(title)) = (&item.source, title)
                && item.title == *url
            {
                item.title = title.clone();
                titled = true;
            }
            if lengthened || titled {
                self.item_changed(item_id);
            }
        }
        if lengthened && let Some(m) = self.member_mut(pid) {
            m.lengthened = Some(item_id);
        }
        if matches!(status, MediaStatus::Failed { .. }) && self.all_failed_on_url() {
            let next = self.item_after(item_id);
            let mut effects = vec![Self::notice(
                None,
                NoticeAction::ItemSkipped { item_id, reason: SkipReason::AllFailed },
            )];
            effects.extend(self.change_item(now_ms, next));
            effects.push(Effect::Persist);
            return effects;
        }
        self.room_dirty = true;
        let mut effects = Vec::new();
        if joined_the_start {
            effects.push(self.broadcast_playback());
        }
        effects.extend(self.reevaluate_wait(now_ms));
        effects
    }

    /// Whoever takes part while the room waits for the start of an item (their player
    /// opened, they joined or came back) is waited for as well: otherwise the item would
    /// start before their player has loaded it. Whether `pid` was added.
    pub(super) fn join_item_start(&mut self, pid: ParticipantId) -> bool {
        match &mut self.stage {
            Stage::Waiting(Wait { reason: WaitReason::ItemStart, waiting_for, .. })
                if !waiting_for.contains(&pid) =>
            {
                waiting_for.push(pid);
                true
            }
            _ => false,
        }
    }

    /// Pressed Ready, or took it back, while the start of an item waits (with the room's
    /// ready check on, for everyone's Ready). Outside a start it means nothing: ignored.
    pub(super) fn set_ready(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        ready: bool,
    ) -> Vec<Effect> {
        if !is_starting(&self.stage) {
            return Vec::new();
        }
        let Some(m) = self.member_mut(pid) else { return Vec::new() };
        if m.info.ready == ready {
            return Vec::new();
        }
        m.info.ready = ready;
        self.room_dirty = true;
        let mut effects = vec![Self::notice(Some(pid), NoticeAction::ReadyChanged { ready })];
        effects.extend(self.reevaluate_wait(now_ms));
        effects
    }

    /// End the wait once everyone it waits for is ready or inactive.
    pub(super) fn reevaluate_wait(&mut self, now_ms: u64) -> Vec<Effect> {
        let Some(wait) = self.stage.wait() else { return Vec::new() };
        let wants_ready = wait.reason.wants_ready()
            && sppy_proto::ready_needed(self.ready_check, self.members.iter().map(|m| &m.info));
        let still_waiting = wait.waiting_for.iter().any(|pid| {
            self.member(*pid).is_some_and(|m| {
                self.counts(m.info.id)
                    && (!matches!(m.info.status, MediaStatus::Ready { .. })
                        || (wants_ready && !m.info.ready))
            })
        });
        if still_waiting {
            return Vec::new();
        }
        self.go(now_ms, StageEvent::WaitOver);
        self.playback_changed();
        self.cause = None;
        vec![self.broadcast_playback(), Self::notice(None, NoticeAction::WaitEnded)]
    }

    /// Host override: end the current wait even though someone is not ready.
    pub(super) fn start_without_waiting(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        req_id: ReqId,
    ) -> Vec<Effect> {
        let Some(wait) = self.stage.wait() else { return Vec::new() };
        // The room goes on without them: the stall it waited for does not hold it again,
        // only a new one does.
        for pid in &wait.waiting_for {
            self.stalled_since.remove(pid);
        }
        self.go(now_ms, StageEvent::WaitOver);
        self.playback_changed();
        self.cause = Some(sppy_proto::Cause { participant_id: pid, req_id });
        vec![self.broadcast_playback(), Self::notice(Some(pid), NoticeAction::WaitEnded)]
    }

    /// Start a `Stalled` wait for participants stalled for at least `stall_hold_secs`.
    pub(super) fn check_stalls(&mut self, now_ms: u64) -> Vec<Effect> {
        let limit_ms = u64::from(self.config.settings.stall_hold_secs) * 1000;
        if limit_ms == 0 || !(self.stage == Stage::Playing) {
            return Vec::new();
        }
        let mut stalled: Vec<ParticipantId> = self
            .stalled_since
            .iter()
            .filter(|(pid, since)| now_ms.saturating_sub(**since) >= limit_ms && self.counts(**pid))
            .map(|(pid, _)| *pid)
            .collect();
        if stalled.is_empty() {
            return Vec::new();
        }
        stalled.sort();
        let position = self.expected_position_ms(now_ms);
        self.rebase(now_ms, position);
        self.go(now_ms, StageEvent::Stalled(stalled));
        self.playback_changed();
        self.cause = None;
        let mut effects = vec![self.broadcast_playback()];
        if let Some(wait) = self.stage.wait() {
            effects.push(Self::notice(None, NoticeAction::WaitStarted { wait: wait.clone() }));
        }
        effects
    }

    /// A player reached the end. Counts only when the server cannot tell the end itself (no
    /// duration of its own): then the item ends once every active participant got there.
    pub(super) fn item_ended(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        item_id: ItemId,
    ) -> Vec<Effect> {
        if self.item_id != Some(item_id) || self.server_duration().is_some() {
            return Vec::new();
        }
        // A stale EOF right after an item change is not an end: at least 3 s, or half the
        // reported length for shorter clips, must have played.
        let reported = self.current_item().and_then(|i| i.duration_ms);
        let min_played = reported.map_or(MIN_PLAYED_MS, |d| MIN_PLAYED_MS.min(d / 2));
        if self.stage.wait().is_some() || self.expected_position_ms(now_ms) < min_played {
            return Vec::new();
        }
        self.ended.insert(pid, self.expected_position_ms(now_ms));
        self.check_item_end(now_ms)
    }

    /// Called every tick and on every end report: move on when the item is over.
    pub(super) fn check_item_end(&mut self, now_ms: u64) -> Vec<Effect> {
        let Some(item) = self.current_item() else { return Vec::new() };
        if self.stage.wait().is_some() {
            return Vec::new();
        }
        let expected = self.expected_position_ms(now_ms);
        let over = match self.server_duration() {
            Some(d) => self.stage == Stage::Playing && expected >= d,
            None => {
                let everyone = self.everyone_ended(now_ms);
                // A player that never reports its end does not hold the room forever.
                let late = item.duration_ms.is_some_and(|d| {
                    self.stage == Stage::Playing && expected >= d.saturating_add(LATE_END_MS)
                });
                everyone || late
            }
        };
        if over { self.finish_item(now_ms) } else { Vec::new() }
    }

    /// Whether everyone who counts has reached the end, and the room is as far as they were.
    pub(super) fn everyone_ended(&self, now_ms: u64) -> bool {
        let counted = self.counted();
        // The room runs past the end until the last one is there; a pause puts it back.
        let limit = self.position_limit(now_ms);
        let there = self.expected_position_ms(now_ms);
        !self.ended.is_empty()
            && counted.iter().all(|p| self.ended.get(p).is_some_and(|at| there >= (*at).min(limit)))
    }

    /// The item was played to its end: it is watched, and what comes next depends on the
    /// repeat mode (the next item, the first after the last, the same again, or a pause at
    /// the end of the last one).
    fn finish_item(&mut self, now_ms: u64) -> Vec<Effect> {
        let Some(item_id) = self.item_id else { return Vec::new() };
        let duration = self.current_item().and_then(|i| i.duration_ms);
        let next = match self.repeat {
            Repeat::Off => self.item_after(item_id),
            Repeat::All => self.item_after(item_id).or(self.playlist.first().map(|i| i.item_id)),
            Repeat::One => Some(item_id),
        };
        if next.is_none() && self.stage != Stage::Playing {
            return Vec::new();
        }
        if let Some(item) = self.playlist.iter_mut().find(|i| i.item_id == item_id) {
            item.watched = true;
        }
        let mut effects: Vec<Effect> = self.broadcast_item(item_id).into_iter().collect();
        match next {
            Some(next) => effects.extend(self.change_item(now_ms, Some(next))),
            None => {
                let expected = self.expected_position_ms(now_ms);
                self.rebase(now_ms, duration.map_or(expected, |d| d.min(expected)));
                self.go(now_ms, StageEvent::LastEnded);
                self.playback_changed();
                self.cause = None;
                effects.push(self.broadcast_playback());
            }
        }
        effects.push(Effect::Persist);
        effects
    }

    pub(super) fn progress(
        &mut self,
        pid: ParticipantId,
        item_id: ItemId,
        delivery: Delivery,
        drift_ms: Option<i64>,
    ) -> Vec<Effect> {
        if self.item_id != Some(item_id) || self.member(pid).is_none() {
            return Vec::new();
        }
        let fell_back = matches!(
            self.progress.get(&pid),
            Some(ProgressEntry { delivery: Delivery::Download { .. }, item_id: prev, .. }) if prev == &item_id
        ) && delivery == Delivery::Stream;
        self.progress
            .insert(pid, ProgressEntry { participant_id: pid, item_id, delivery, drift_ms });
        self.progress_dirty = true;
        let first = fell_back
            && self.member_mut(pid).is_some_and(|m| m.fell_back.replace(item_id) != Some(item_id));
        if first {
            vec![Self::notice(Some(pid), NoticeAction::DeliveryFellBack { participant_id: pid })]
        } else {
            Vec::new()
        }
    }

    pub(super) fn flush_progress(&mut self, now_ms: u64) -> Vec<Effect> {
        if !self.progress_dirty
            || self
                .last_progress_ms
                .is_some_and(|t| now_ms.saturating_sub(t) < PROGRESS_INTERVAL_MS)
        {
            return Vec::new();
        }
        self.progress_dirty = false;
        self.last_progress_ms = Some(now_ms);
        let mut entries: Vec<ProgressEntry> = self.progress.values().cloned().collect();
        entries.sort_by_key(|e| e.participant_id);
        vec![Effect::Broadcast { msg: ServerMsg::ProgressBatch { entries } }]
    }

    pub(super) fn chat(&mut self, pid: ParticipantId, text: String) -> Vec<Effect> {
        if text.chars().count() > MAX_CHAT_CHARS {
            return Vec::new();
        }
        // One visible line: a line break would let a message pass for someone else's.
        let text = sppy_common::text::one_line(&text, MAX_CHAT_CHARS);
        if text.is_empty() {
            return Vec::new();
        }
        let Some(m) = self.members.iter_mut().find(|m| m.info.id == pid) else {
            return Vec::new();
        };
        let msg = ChatMessage { from: pid, nickname: m.info.nickname.clone(), text };
        self.chat.push_back(msg.clone());
        while self.chat.len() > CHAT_HISTORY {
            self.chat.pop_front();
        }
        vec![Effect::Broadcast { msg: ServerMsg::Event(Event::Chat(msg)) }]
    }

    /// Every active participant failed on the current URL item.
    fn all_failed_on_url(&self) -> bool {
        if !matches!(self.current_item().map(|i| &i.source), Some(Source::Url { .. })) {
            return false;
        }
        let mut connected = self
            .members
            .iter()
            .filter(|m| m.info.connected && m.info.status != MediaStatus::PlayerClosed)
            .peekable();
        connected.peek().is_some()
            && connected.all(|m| matches!(m.info.status, MediaStatus::Failed { .. }))
    }
}

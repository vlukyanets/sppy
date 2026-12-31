//! Participant statuses, holds, end of item, delivery progress and chat (spec §4.5, §6.4).

use sppy_common::text::one_line;
use sppy_proto::{
    ChatMessage, Delivery, ErrorCode, Event, MAX_CHAT_CHARS, NoticeAction, ParticipantId,
    PlayerReport, ProgressEntry, Repeat, Report, ReqId, ServerMsg, SkipReason, Source, Stage,
    Telemetry, Wait, WaitReason,
};

use super::stage::{is_starting, without};
use super::{Effect, MAX_REPORTED_CHARS, MAX_REPORTED_DURATION_MS, Member, Room, StageEvent};

const CHAT_HISTORY: usize = 50;
const PROGRESS_INTERVAL_MS: u64 = 1000;
/// Without a duration of its own, the server moves on this long after the largest
/// reported end even if not every player has reported reaching it.
const LATE_END_MS: u64 = 10_000;
/// A player that still plays, and tells no length, once the room is this far past the one
/// known shows that it is wrong. (Clients stop telling it 5 s past it.)
const PLAYED_PAST_MS: u64 = 2_000;
/// With an unknown duration, an end before this position is a stale one.
const MIN_PLAYED_MS: u64 = 3000;

impl Room {
    /// What `pid` says of itself. A report about an earlier start of the item (or another
    /// one) says nothing about this one.
    pub(super) fn report(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        report: Report,
    ) -> Vec<Effect> {
        if report.run != self.run || self.item_id.is_none() {
            return Vec::new();
        }
        let Some(m) = self.member_mut(pid) else { return Vec::new() };
        if !m.report_rate.try_take(now_ms) {
            // It may say what the room waits for: kept, not dropped.
            m.run.pending_report = Some(report);
            return Vec::new();
        }
        m.run.pending_report = None;
        self.apply_report(now_ms, pid, report)
    }

    /// Reports over the limit, as soon as it allows them.
    pub(super) fn apply_pending_reports(&mut self, now_ms: u64) -> Vec<Effect> {
        let pending: Vec<_> = self
            .members
            .iter_mut()
            .filter_map(|m| m.run.pending_report.take().map(|report| (m.info.id, report)))
            .collect();
        pending.into_iter().flat_map(|(pid, report)| self.report(now_ms, pid, report)).collect()
    }

    fn apply_report(&mut self, now_ms: u64, pid: ParticipantId, report: Report) -> Vec<Effect> {
        let Report { player, ready, title, duration_ms, .. } = report;
        let player = match player {
            PlayerReport::Failed { message } => {
                PlayerReport::Failed { message: one_line(&message, MAX_REPORTED_CHARS) }
            }
            other => other,
        };
        let mut effects = Vec::new();
        let player_changed = self.member(pid).is_some_and(|m| m.info.status != player);
        if player_changed {
            effects.extend(self.set_player(now_ms, pid, player.clone()));
        }
        if player.is_ready() {
            let plays = player == PlayerReport::Ready;
            self.tell_of_item(now_ms, pid, plays, title, duration_ms);
        }
        if player_changed
            && let PlayerReport::Failed { .. } = player
            && let Some(skipped) = self.skip_if_all_failed(now_ms)
        {
            effects.extend(skipped);
            return effects;
        }
        let ready_changed = self.set_ready(pid, ready);
        if ready_changed {
            effects.push(Self::notice(Some(pid), NoticeAction::ReadyChanged { ready }));
        }
        if player_changed || ready_changed {
            self.room_dirty = true;
            effects.extend(match player {
                PlayerReport::Closed => self.go_on_with_the_others(now_ms),
                _ => self.reevaluate_wait(now_ms),
            });
        }
        if player_changed && player == PlayerReport::Ended {
            effects.extend(self.check_item_end(now_ms));
        }
        effects
    }

    fn set_player(&mut self, now_ms: u64, pid: ParticipantId, player: PlayerReport) -> Vec<Effect> {
        // While the item waits to start, only an end the room was moved to is one.
        let there = self.expected_position_ms(now_ms);
        let ended_at = (player == PlayerReport::Ended
            && (!is_starting(&self.stage) || there >= MIN_PLAYED_MS))
            .then_some(there);
        let counted_before = self.counts(pid);
        let Some(m) = self.member_mut(pid) else { return Vec::new() };
        // Opened again (reloaded, restarted), its player may find the item longer.
        if !player.is_ready() {
            m.lengthened = None;
        }
        m.run.ended_at = ended_at;
        let stalled = player == PlayerReport::Stalled;
        m.run.stalled_since = stalled.then(|| m.run.stalled_since.unwrap_or(now_ms));
        m.info.status = player;
        if stalled {
            self.on_the_way(pid);
        }
        if !counted_before && self.counts(pid) && self.join_wait(pid) {
            vec![self.broadcast_playback()]
        } else {
            Vec::new()
        }
    }

    /// What `pid`'s player calls the current item, and how long it finds it: `None` if it
    /// does not know, or has played on past the length it told before. `plays`: it is not
    /// at the end.
    fn tell_of_item(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        plays: bool,
        title: Option<String>,
        duration_ms: Option<u64>,
    ) {
        // Only from whoever may control: a guest could name it for everyone, or make it
        // hours long.
        let Some(item_id) = self.item_id.filter(|_| self.can_control(pid)) else { return };
        let title = title.map(|t| one_line(&t, MAX_REPORTED_CHARS)).filter(|t| !t.is_empty());
        let duration_ms = duration_ms.filter(|d| *d <= MAX_REPORTED_DURATION_MS);
        let server_knows = self.server_duration().is_some();
        let expected = self.expected_position_ms(now_ms);
        // Each change goes to everyone: a participant lengthens an item once each time its
        // player opens it, however often (or however craftily) the player reports.
        let lengthened_already = self.member(pid).is_some_and(|m| m.lengthened == Some(item_id));
        let Some(item) = self.playlist.iter_mut().find(|i| i.item_id == item_id) else { return };
        // Players' reports only when the server could not read the file; the largest one, so
        // that one participant cannot shorten the item for everyone.
        let lengthened = !server_knows
            && !lengthened_already
            && duration_ms > item.duration_ms
            && (item.duration_ms.is_some() || duration_ms > Some(expected));
        // A live stream: the length a player found when it opened it is that of what there
        // was then. A player no longer tells a length it has played past; one it finds
        // when the room is past that already is no length either.
        let endless = !server_knows
            && plays
            && duration_ms.is_none()
            && item
                .duration_ms
                .is_some_and(|known| expected >= known.saturating_add(PLAYED_PAST_MS));
        if lengthened || endless {
            item.duration_ms = duration_ms;
        }
        // Only a link's title is the player's to tell: a library file has its own, and the
        // player names it after its URL, which carries the participant's token.
        let mut titled = false;
        if let (Source::Url { url }, Some(title)) = (&item.source, title)
            && item.title == *url
        {
            titled = item.title != title;
            item.title = title;
        }
        if lengthened || endless || titled {
            self.item_changed(item_id);
        }
        if lengthened && let Some(m) = self.member_mut(pid) {
            m.lengthened = Some(item_id);
        }
    }

    /// Whoever takes part while the room waits for the start of an item (their player
    /// opened, they joined or came back) is waited for as well: otherwise the item would
    /// start before their player has loaded it. So is the first to come while the room
    /// waits for someone buffering who has gone. Whether `pid` was added.
    pub(super) fn join_wait(&mut self, pid: ParticipantId) -> bool {
        let first = !self.counted().iter().any(|p| *p != pid);
        match &mut self.stage {
            Stage::Waiting(Wait { reason, waiting_for, .. })
                if (*reason == WaitReason::ItemStart || first) && !waiting_for.contains(&pid) =>
            {
                waiting_for.push(pid);
                true
            }
            _ => false,
        }
    }

    /// Pressed Ready, or took it back, while the start of an item waits (with the room's
    /// ready check on, for everyone's Ready). Outside a start it means nothing: ignored.
    /// Whether it changed.
    fn set_ready(&mut self, pid: ParticipantId, ready: bool) -> bool {
        is_starting(&self.stage)
            && self
                .member_mut(pid)
                .is_some_and(|m| std::mem::replace(&mut m.info.ready, ready) != ready)
    }

    /// Whom the current wait is really for: they count and are not ready.
    pub(super) fn holding_up(&self) -> Vec<ParticipantId> {
        let Some(wait) = self.stage.wait() else { return Vec::new() };
        let wants_ready = wait.reason.wants_ready()
            && sppy_proto::ready_needed(self.ready_check, self.members.iter().map(|m| &m.info));
        let holds = |pid: &ParticipantId| {
            self.member(*pid).is_some_and(|m| {
                self.counts(m.info.id)
                    && (!m.info.status.is_ready()
                        || (wants_ready && !m.info.ready)
                        || self.may_be_on_the_way(m.info.id))
            })
        };
        wait.waiting_for.iter().copied().filter(holds).collect()
    }

    /// Whether anyone has a player with the item, waited for or not.
    pub(super) fn watched(&self) -> bool {
        self.members.iter().any(|m| m.info.is_watching())
    }

    /// End the wait once everyone it waits for is ready or inactive. While nobody watches
    /// it goes on: the item would play to an empty room.
    pub(super) fn reevaluate_wait(&mut self, now_ms: u64) -> Vec<Effect> {
        if self.stage.wait().is_none() || !self.watched() || !self.holding_up().is_empty() {
            return Vec::new();
        }
        self.end_wait(now_ms)
    }

    pub(super) fn end_wait(&mut self, now_ms: u64) -> Vec<Effect> {
        self.go(now_ms, StageEvent::WaitOver);
        self.playback_changed();
        self.cause = None;
        vec![self.broadcast_playback(), Self::notice(None, NoticeAction::WaitEnded)]
    }

    /// End the current wait even though someone is not ready.
    pub(super) fn start_without_waiting(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        req_id: ReqId,
    ) -> Vec<Effect> {
        let Some(wait) = self.stage.wait() else { return Vec::new() };
        // The room goes on without them: the stall it waited for does not hold it again,
        // only a new one does.
        for m in self.members.iter_mut().filter(|m| wait.waiting_for.contains(&m.info.id)) {
            m.run.stalled_since = None;
        }
        self.go(now_ms, StageEvent::WaitOver);
        self.playback_changed();
        self.cause = Some(sppy_proto::Cause { participant_id: pid, req_id });
        vec![self.broadcast_playback(), Self::notice(Some(pid), NoticeAction::WaitEnded)]
    }

    /// Whether the room reckons with `target` from now on. Without them it goes on at once.
    pub(super) fn set_wait(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        req_id: ReqId,
        target: ParticipantId,
        wait: bool,
    ) -> Vec<Effect> {
        let Some(m) = self.member_mut(target).filter(|m| !m.info.is_host) else {
            return self.denied(pid, req_id, ErrorCode::InvalidRequest);
        };
        m.info.waited_for = wait;
        let mut effects = vec![
            self.broadcast_room(),
            Self::notice(Some(pid), NoticeAction::WaitChanged { participant_id: target, wait }),
        ];
        if wait {
            if self.counts(target) && self.join_wait(target) {
                effects.push(self.broadcast_playback());
            }
            return effects;
        }
        // It may have been their player that kept a broken item from being skipped.
        if let Some(skipped) = self.skip_if_all_failed(now_ms) {
            effects.extend(skipped);
            return effects;
        }
        let Some(wait) = self.stage.wait() else { return effects };
        let listed = wait.waiting_for.contains(&target);
        without(&mut self.stage, target);
        // Also when it was not for them: the others may need no Ready any more.
        let over = self.reevaluate_wait(now_ms);
        if listed && over.is_empty() {
            effects.push(self.broadcast_playback());
        }
        effects.extend(over);
        effects
    }

    /// Start a `Stalled` wait for participants stalled for at least `stall_hold_secs`.
    pub(super) fn check_stalls(&mut self, now_ms: u64) -> Vec<Effect> {
        let limit_ms = u64::from(self.config.settings.stall_hold_secs) * 1000;
        if limit_ms == 0 || !(self.stage == Stage::Playing) {
            return Vec::new();
        }
        let mut stalled: Vec<ParticipantId> = self
            .members
            .iter()
            .filter(|m| m.info.takes_part())
            .filter(|m| {
                m.run.stalled_since.is_some_and(|since| now_ms.saturating_sub(since) >= limit_ms)
            })
            .map(|m| m.info.id)
            .collect();
        if stalled.is_empty() {
            return Vec::new();
        }
        stalled.sort();
        let position = self.expected_position_ms(now_ms);
        self.rebase(now_ms, position);
        self.go(now_ms, StageEvent::Stalled(stalled.clone()));
        self.playback_changed();
        self.cause = None;
        let mut effects = vec![self.broadcast_playback()];
        if let Some(wait) = self.stage.wait() {
            effects.push(Self::notice(None, NoticeAction::WaitStarted { wait: wait.clone() }));
        }
        for pid in stalled {
            // Marked and waited for again, they hold the room up with the same stall.
            let fresh = self.member_mut(pid).is_some_and(|m| {
                let since = m.run.stalled_since;
                std::mem::replace(&mut m.run.counted_stall, since) != since
            });
            if fresh {
                effects.extend(self.delayed_by(pid));
            }
        }
        effects
    }

    /// Called every tick and when a player reaches the end: move on when the item is over.
    /// A paused room stays where it is, also at the end, until someone presses Play.
    pub(super) fn check_item_end(&mut self, now_ms: u64) -> Vec<Effect> {
        let Some(item) = self.current_item() else { return Vec::new() };
        if self.stage != Stage::Playing {
            return Vec::new();
        }
        let expected = self.expected_position_ms(now_ms);
        let over = match self.server_duration() {
            Some(d) => expected >= d,
            None => {
                let everyone = self.everyone_ended(now_ms);
                // A player that never reports its end does not hold the room forever.
                let late =
                    item.duration_ms.is_some_and(|d| expected >= d.saturating_add(LATE_END_MS));
                everyone || late
            }
        };
        if over { self.finish_item(now_ms) } else { Vec::new() }
    }

    /// Whether everyone who counts has reached the end, and the room is as far as they were.
    pub(super) fn everyone_ended(&self, now_ms: u64) -> bool {
        let there = self.expected_position_ms(now_ms);
        // An end right after the start is a stale one: at least 3 s, or half the reported
        // length for shorter clips, must have played.
        let reported = self.current_item().and_then(|i| i.duration_ms);
        let min_played = reported.map_or(MIN_PLAYED_MS, |d| MIN_PLAYED_MS.min(d / 2));
        // The room runs past the end until the last one is there; a pause puts it back.
        let limit = self.position_limit(now_ms);
        let ended = |pid: &ParticipantId| {
            let at = self.member(*pid).and_then(|m| m.run.ended_at);
            at.is_some_and(|at| there >= at.min(limit))
        };
        // With nobody to reckon with, only the clock says that an item is over.
        let counted = self.counted();
        there >= min_played && !counted.is_empty() && counted.iter().all(ended)
    }

    /// The item was played to its end: it is watched, and what comes next depends on the
    /// repeat mode (the next item, the first after the last, the same again). With nothing
    /// left that can be played, the room pauses at the end.
    fn finish_item(&mut self, now_ms: u64) -> Vec<Effect> {
        let Some(item_id) = self.item_id else { return Vec::new() };
        let duration = self.current_item().and_then(|i| i.duration_ms);
        let next = match self.repeat {
            Repeat::Off | Repeat::All => self.item_to_come(item_id),
            Repeat::One => Some(item_id),
        };
        // Something can be played: the others are tried again.
        self.tried.clear();
        let (playable, skipped) = self.playable_from(next);
        if let Some(item) = self.playlist.iter_mut().find(|i| i.item_id == item_id) {
            item.watched = true;
        }
        let mut effects: Vec<Effect> = self.broadcast_item(item_id).into_iter().collect();
        match playable {
            Some(_) => effects.extend(self.change_item(now_ms, next, true)),
            None => {
                let expected = self.expected_position_ms(now_ms);
                self.rebase(now_ms, duration.map_or(expected, |d| d.min(expected)));
                self.go(now_ms, StageEvent::LastEnded);
                self.playback_changed();
                self.cause = None;
                effects.push(self.broadcast_playback());
                effects.extend(skipped);
            }
        }
        effects.push(Effect::Persist);
        effects
    }

    /// How the item arrives at `pid`. About an earlier start it says nothing of this one.
    pub(super) fn telemetry(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        telemetry: Telemetry,
    ) -> Vec<Effect> {
        let Telemetry { run, delivery, download_failed, drift_ms } = telemetry;
        let Some(item_id) = self.item_id.filter(|_| run == self.run) else { return Vec::new() };
        let Some(m) = self.member_mut(pid) else { return Vec::new() };
        m.run.told_drift_at = Some(now_ms);
        let fell_back = download_failed && delivery == Delivery::Stream;
        let first = fell_back && m.fell_back.replace(item_id) != Some(item_id);
        m.run.progress = Some(ProgressEntry { participant_id: pid, item_id, delivery, drift_ms });
        self.progress_dirty = true;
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
        let mut entries: Vec<ProgressEntry> =
            self.members.iter().filter_map(|m| m.run.progress.clone()).collect();
        entries.sort_by_key(|e| e.participant_id);
        vec![Effect::Broadcast { msg: ServerMsg::ProgressBatch { entries } }]
    }

    pub(super) fn chat(&mut self, pid: ParticipantId, text: String) -> Vec<Effect> {
        if text.chars().count() > MAX_CHAT_CHARS {
            return Vec::new();
        }
        // One visible line: a line break would let a message pass for someone else's.
        let text = one_line(&text, MAX_CHAT_CHARS);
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

    /// Go on to the next item if nobody the room reckons with can open this one.
    fn skip_if_all_failed(&mut self, now_ms: u64) -> Option<Vec<Effect>> {
        let item_id = self.item_id.filter(|_| self.all_failed())?;
        self.tried.push(item_id);
        let next = self.item_to_come(item_id);
        let skipped = NoticeAction::ItemSkipped { item_id, reason: SkipReason::AllFailed };
        let mut effects = vec![Self::notice(None, skipped)];
        effects.extend(self.change_item(now_ms, next, self.stage.wants_to_play()));
        effects.push(Effect::Persist);
        Some(effects)
    }

    /// Someone went away or came back: an item that only they might have opened gives way to
    /// the next, a wait that was for them is over.
    pub(super) fn go_on_with_the_others(&mut self, now_ms: u64) -> Vec<Effect> {
        match self.skip_if_all_failed(now_ms) {
            Some(skipped) => skipped,
            None => self.reevaluate_wait(now_ms),
        }
    }

    /// Whether the current item failed for those here, and nobody else who has a place in
    /// the room may still open it: not someone whose connection dropped either.
    fn all_failed(&self) -> bool {
        let starting = is_starting(&self.stage);
        // A file that has played is there: the room stays with it, as when everyone closes the
        // player. A link may have died for good.
        if !starting && self.current_item().is_some_and(|i| i.source.file_id().is_some()) {
            return false;
        }
        let failed = |m: &&Member| matches!(m.info.status, PlayerReport::Failed { .. });
        let waited_for = || self.members.iter().filter(|m| m.info.waited_for);
        // Once it has played, whoever closed the player may come back to it.
        let given_up = |m: &Member| starting && m.info.status == PlayerReport::Closed;
        waited_for().any(|m| m.info.connected && failed(&m))
            && waited_for().all(|m| failed(&m) || given_up(m))
    }
}

//! Keeping the loaded item in step with the room: following it (speed, jumps, play and
//! pause), taking the user's own actions to it, and the undo of someone's jump.

use sppy_player_types::{PlayerCmd, PlayerEvent};
use sppy_proto::{
    Action, FOLLOW_SLOWEST_MS, LagPolicy, MAX_WAITED_LAG_MS, ParticipantId, PlayerReport, ReqId,
    Right, RoomState, WaitReason,
};
use sppy_sync::{
    CatchUp, Classified, Correction, DriftController, EchoFilter, Observed, PendingOp, RawEvent,
    SyncParams, Target, UserAction,
};

use crate::ClientMachine;
use crate::api::{ConnState, UiEvent, UndoSeek};
use crate::item::Media;
use crate::notice::{NO_PERMISSION, nickname, waiting_line};

const ECHO_TIMEOUT_MS: u64 = 1000;
/// After a user action, leave the player alone until the server answers (or this long).
const AWAIT_REPLY_MS: u64 = 2000;
/// The same while the server says nothing at all: the connection may be dead, which is
/// noticed after 10 s, and then the player is its user's.
const AWAIT_SILENT_MS: u64 = 15_000;
/// A jump we did not cause gets this long to land before the player is corrected.
const FOREIGN_JUMP_GRACE_MS: u64 = 1500;
/// The drift goes to the room at most this often.
const DRIFT_REPORT_MS: u64 = 1000;
/// How long the room's last jump can be taken back.
const UNDO_WINDOW_MS: u64 = 30_000;
/// A seek key held down moves the player many times a second: the room gets the latest of
/// those seeks at most this often, as the server refuses more than a few a second.
const SEEK_EVERY_MS: u64 = 250;
/// Why the player was taken back is said at most this often.
const SAY_WHY_EVERY_MS: u64 = 2000;
/// A player this far past the end of its copy shows that it is not the end: a live stream
/// grows after it was opened.
const PAST_THE_END_MS: u64 = 1000;
/// The room has stopped for me, but I am closer than this: no distance to play.
const AS_GOOD_AS_THERE_MS: u64 = 250;
/// Once the room is this far past it, and my player past it as well, the room is no longer
/// told that length: it would take the item for over (10 s past it).
const NO_LENGTH_MS: u64 = 5000;

#[derive(Debug)]
pub(crate) struct Follow {
    // Of the player: a new one starts with new ones.
    echo: EchoFilter,
    controller: DriftController,
    room: InRoom,
}

/// What is true in one room: gone as a whole when its server is left.
#[derive(Debug, Default)]
struct InRoom {
    /// A request of mine the room has not answered yet, and when it was made.
    awaiting: Option<(ReqId, u64)>,
    /// When the server last said something.
    heard_ms: u64,
    /// When the room was last asked to seek ([`SEEK_EVERY_MS`]).
    last_seek_ms: Option<u64>,
    /// A seek that came sooner than that: sent on a later tick, unless replaced.
    held_seek: Option<u64>,
    /// The connection is lost and the user has taken the player: it follows the room again
    /// once there is one.
    on_its_own: bool,
    /// When I was last told that I do not control the room ([`SAY_WHY_EVERY_MS`]).
    said_why_ms: Option<u64>,
    undo: Option<Undo>,
    /// I took a jump back to this position: its own notice offers no undo.
    undoing: Option<u64>,
    /// While the room waits for participants whose player stalled or is behind.
    stop: Option<Stop>,
}

#[derive(Debug)]
struct Undo {
    seek: UndoSeek,
    /// When the jump happened.
    since_ms: u64,
}

#[derive(Debug, Default)]
struct Stop {
    /// For whom the room has stopped until they catch up, as far as they are not there yet.
    laggards: Vec<ParticipantId>,
    /// I am one of them, and my player plays on to where the room stands.
    playing_on: bool,
}

impl Follow {
    pub fn new(params: &SyncParams) -> Follow {
        Follow {
            echo: EchoFilter::new(ECHO_TIMEOUT_MS),
            controller: DriftController::new(params.clone()),
            room: InRoom::default(),
        }
    }

    pub fn undo(&self) -> Option<&UndoSeek> {
        self.room.undo.as_ref().map(|u| &u.seek)
    }

    pub fn laggards(&self) -> &[ParticipantId] {
        self.room.stop.as_ref().map_or(&[], |s| &s.laggards)
    }

    pub fn playing_on(&self) -> bool {
        self.room.stop.as_ref().is_some_and(|s| s.playing_on)
    }

    fn stand_with_the_room(&mut self) {
        if let Some(stop) = &mut self.room.stop {
            stop.playing_on = false;
        }
    }
}

impl Media {
    /// Where the player is now, from its last report: players report no position while
    /// they stand still.
    pub(crate) fn position(&self, now: u64) -> u64 {
        if self.paused || self.buffering {
            return self.pos_ms;
        }
        let gone = (now.saturating_sub(self.pos_at_ms) as f64 * self.speed).round() as u64;
        let position = self.pos_ms + gone;
        self.end().map_or(position, |end| position.min(end))
    }

    /// The furthest the player can go, as far as that is known.
    fn end(&self) -> Option<u64> {
        self.ends_at.map(|end| end.max(self.pos_ms))
    }

    /// The player reports that it is at `ms`.
    fn arrived(&mut self, ms: u64, now: u64) {
        self.pos_ms = ms;
        self.pos_at_ms = now;
        let possible = |end: &u64| ms <= end.saturating_add(PAST_THE_END_MS);
        // An end once disproved is not believed again, even if the player goes back.
        if self.ends_at.is_some_and(|end| !possible(&end)) {
            self.ends_at = self.duration_ms.filter(possible);
        }
    }

    /// Take the position as it is now, before the player starts or stops moving or changes
    /// speed.
    fn hold_position(&mut self, now: u64) {
        self.pos_ms = self.position(now);
        self.pos_at_ms = now;
    }
}

impl ClientMachine {
    /// Where my player is now, if it has the item.
    pub(crate) fn player_position(&self) -> Option<u64> {
        self.loaded_media().map(|m| m.position(self.now))
    }

    /// A new player starts with nothing to echo and nothing to settle.
    pub(crate) fn follow_on_player_opened(&mut self) {
        self.follow.echo = EchoFilter::new(ECHO_TIMEOUT_MS);
        self.follow.controller = DriftController::new(self.settings.sync.clone());
    }

    pub(crate) fn follow_on_load_issued(&mut self) {
        self.follow.echo.issued(self.now, PendingOp::Load);
        // Its user has not touched what is opened now.
        self.follow.room.on_its_own = false;
    }

    pub(crate) fn follow_on_item_left(&mut self) {
        self.follow.room.held_seek = None;
    }

    /// A seek held back, and a jump to take back, were in the run before.
    pub(crate) fn follow_on_new_run(&mut self) {
        self.follow.room.held_seek = None;
        self.follow.room.undo = None;
    }

    /// Before an event that starts, stops or changes how the player moves, take its
    /// position as it is: before the item's own handling of the event.
    pub(crate) fn follow_before_event(&mut self, ev: &PlayerEvent) {
        let now = self.now;
        if let PlayerEvent::Pause(_) | PlayerEvent::Speed(_) | PlayerEvent::Buffering(_) = ev
            && let Some(m) = self.media_mut()
        {
            m.hold_position(now);
        }
    }

    /// Position reports and what the user did in the player: after the item's own handling.
    pub(crate) fn follow_event(&mut self, ev: &PlayerEvent) {
        let now = self.now;
        let threshold = self.settings.sync.seek_threshold_ms;
        let seek_pending = self.follow.echo.seek_pending(now);
        let loaded = self.loaded_media().is_some();
        let Some(m) = self.media_mut() else { return };
        let raw = match *ev {
            PlayerEvent::TimePos(ms) => {
                if loaded && ms.abs_diff(m.position(now)) > threshold && !seek_pending {
                    m.foreign_jump_until = now + FOREIGN_JUMP_GRACE_MS;
                }
                m.arrived(ms, now);
                // Not only on the next tick: every bit past the stop has to be taken back.
                if self.follow.playing_on() && !self.still_playing_on() {
                    self.follow_room();
                }
                return;
            }
            PlayerEvent::Pause(paused) => {
                m.paused = paused;
                RawEvent::Pause(paused)
            }
            PlayerEvent::Seeked { position_ms } => {
                m.foreign_jump_until = 0;
                m.arrived(position_ms, now);
                RawEvent::Seeked { position_ms }
            }
            PlayerEvent::Speed(speed) => {
                m.speed = speed;
                RawEvent::Speed(speed)
            }
            PlayerEvent::FileLoaded { .. } => {
                m.pos_ms = 0;
                m.pos_at_ms = now;
                self.follow.echo.load_finished();
                self.follow.controller.reset_settle(now);
                self.follow.controller.forget_speed();
                return;
            }
            _ => return,
        };
        if loaded {
            self.classify(raw);
        }
    }

    /// Left alone, the player gets the room's speed back at once, whatever it is doing: later
    /// the speed may be one its user has set.
    pub(crate) fn set_catch_up(&mut self, catch_up: CatchUp) {
        self.settings.catch_up = catch_up;
        if catch_up != CatchUp::Off || !self.player.is_open() {
            return;
        }
        let room_speed = self.conn.playback.as_ref().map_or(1.0, |p| p.speed);
        if let Some(c) = self.follow.controller.leave_alone(room_speed) {
            self.apply_correction(c);
        }
    }

    /// The configured way of catching up, as far as the player can do it.
    fn catch_up(&self) -> CatchUp {
        match self.settings.catch_up {
            CatchUp::Speed if self.player.capabilities().is_some_and(|c| !c.speed) => {
                CatchUp::Jumps
            }
            other => other,
        }
    }

    fn classify(&mut self, ev: RawEvent) {
        // A player left alone neither follows the room nor steers it.
        if self.settings.catch_up == CatchUp::Off {
            return;
        }
        let now = self.now;
        let Some(position_ms) = self.player_position() else { return };
        if let RawEvent::Seeked { position_ms: landed_ms } = ev
            && let Some(target_ms) = self.stopped_at_the_end(landed_ms)
        {
            self.follow.echo.observe(now, RawEvent::Seeked { position_ms: target_ms }, landed_ms);
            // How far short it fell is no measure of how long seeks take.
            self.follow.controller.forget_seek();
            return;
        }
        match self.follow.echo.observe(now, ev, position_ms) {
            Classified::Ours => {
                if let RawEvent::Seeked { position_ms } = ev
                    && let Some(target) = self.target()
                {
                    self.follow.controller.seek_landed(&target, position_ms);
                }
            }
            Classified::Ignored => {}
            // Waiting at the start for a negative offset, the player is kept paused: a
            // Play there would tell the room the player's 0:00, which is the rest of the
            // offset ahead of the room. It is paused again on the next tick.
            Classified::User(UserAction::Play { .. }) if self.waiting_for_offset() => {}
            Classified::User(action) => self.user_action(action),
            Classified::RevertSpeed => {
                let room_speed = self.conn.playback.as_ref().map_or(1.0, |p| p.speed);
                let speed = self.follow.controller.desired_speed(room_speed);
                self.follow.echo.issued(now, PendingOp::Speed(speed));
                self.player_cmd(PlayerCmd::SetSpeed(speed));
            }
        }
    }

    /// The room is past the end of my copy, or nearly, and my player was sent after it: it
    /// stopped at `landed_ms`, its end, which is no jump of the user's. Where it was sent.
    fn stopped_at_the_end(&mut self, landed_ms: u64) -> Option<u64> {
        let target_ms = self.follow.echo.awaited_seek(self.now)?;
        let m = self.media_mut()?;
        let end = m.end()?;
        if target_ms < end || landed_ms >= end {
            return None;
        }
        m.ends_at = Some(landed_ms);
        Some(target_ms)
    }

    /// The user played, paused or jumped in the player: the room does it for everyone.
    fn user_action(&mut self, action: UserAction) {
        // A lag measured before it is not one after it, and a jump of the user's is none.
        let now = self.now;
        if let Some(m) = self.media_mut() {
            m.drift_ms = None;
            m.drift_at_ms = now;
        }
        if matches!(self.conn.state, ConnState::Reconnecting { .. }) {
            self.leave_to_its_user();
            return;
        }
        // The server would refuse it, a round trip later: back to where the room is now.
        if !self.controls_room() {
            self.say_why_not();
            // Playing on from where they jumped to would make the room wait for that.
            if let UserAction::Seek { .. } = action {
                self.follow.stand_with_the_room();
            }
            self.follow.controller.catch_up_now(now);
            self.follow_room();
            return;
        }
        // The room's timeline, not my shifted one.
        let offset = self.settings.offset_ms;
        let room = |p| sppy_sync::room_position(p, offset);
        // On its way to where the room stands, my player must not take it back.
        let playing_on = self.follow.playing_on();
        let here = |p| (!playing_on).then(|| room(p));
        let req = match action {
            UserAction::Pause { position_ms } => {
                // It carries the position: a seek held back is no longer needed.
                self.follow.room.held_seek = None;
                let position_ms = here(position_ms);
                Some(self.request(Action::Pause { position_ms }))
            }
            UserAction::Play { position_ms } => {
                // The room may be waiting for someone: playing locally would just be
                // undone, so say why.
                if let Some(text) = self.waiting_text() {
                    self.osd(&text);
                }
                self.follow.room.held_seek = None;
                let position_ms = here(position_ms);
                Some(self.request(Action::Play { position_ms }))
            }
            UserAction::Seek { position_ms } => self.seek_room(room(position_ms)),
        };
        if let Some(req) = req {
            self.follow.room.awaiting = Some((req, self.now));
        }
    }

    /// No server to ask, and what is known of the room gets old: taken after it, the player
    /// would undo again and again what its user does.
    fn leave_to_its_user(&mut self) {
        self.follow.room.awaiting = None;
        self.follow.room.held_seek = None;
        self.follow.stand_with_the_room();
        if !std::mem::replace(&mut self.follow.room.on_its_own, true) {
            self.osd("No connection: this moves only your player, until the room is back");
            // In the middle of catching up it would keep that speed.
            let room_speed = self.conn.playback.as_ref().map_or(1.0, |p| p.speed);
            if let Some(c) = self.follow.controller.leave_alone(room_speed) {
                self.apply_correction(c);
            }
        }
    }

    /// An action of the user's still on its way to the room will not get there.
    pub(crate) fn follow_on_connection_lost(&mut self) {
        if self.follow.room.awaiting.is_some() || self.follow.room.held_seek.is_some() {
            self.leave_to_its_user();
        }
    }

    pub(crate) fn follow_on_server_heard(&mut self) {
        self.follow.room.heard_ms = self.now;
    }

    fn controls_room(&self) -> bool {
        let (Some(me), Some(room)) = (self.conn.me, &self.conn.room) else { return false };
        room.allows(me, Right::Control)
    }

    fn say_why_not(&mut self) {
        let now = self.now;
        if self.follow.room.said_why_ms.is_some_and(|t| now.saturating_sub(t) < SAY_WHY_EVERY_MS) {
            return;
        }
        self.follow.room.said_why_ms = Some(now);
        self.osd(NO_PERMISSION);
        // Not every player can show it.
        self.emit(UiEvent::Error(NO_PERMISSION.into()));
    }

    /// Asks the room to seek, unless it was asked less than [`SEEK_EVERY_MS`] ago: then the
    /// position is held for a later tick, and a newer seek replaces it.
    pub(crate) fn seek_room(&mut self, position_ms: u64) -> Option<ReqId> {
        let now = self.now;
        if self.follow.room.last_seek_ms.is_some_and(|t| now.saturating_sub(t) < SEEK_EVERY_MS) {
            self.follow.room.held_seek = Some(position_ms);
            return None;
        }
        self.follow.room.held_seek = None;
        self.follow.room.last_seek_ms = Some(now);
        Some(self.request(Action::Seek { position_ms }))
    }

    /// "Waiting for alice, bob" while the room waits.
    fn waiting_text(&self) -> Option<String> {
        let wait = self.conn.playback.as_ref()?.wait()?;
        let room = self.conn.room.as_ref()?;
        Some(waiting_line(wait, room, &self.conn.progress, self.conn.me, self.follow.laggards()))
    }

    /// The room plays, but not yet as far in as my negative offset: my player waits at
    /// the start of the item.
    fn waiting_for_offset(&self) -> bool {
        self.settings.offset_ms < 0
            && self.conn.playback.as_ref().is_some_and(|pb| pb.is_playing())
            && self.target().is_some_and(|t| !t.playing)
    }

    /// Where my player should be now, for the item it has: the room's position shifted by
    /// my offset, but not past the end of my copy, which may be shorter than the others'.
    pub(crate) fn target(&self) -> Option<Target> {
        let pb = self.conn.playback.as_ref()?;
        if pb.item_id.is_none() || pb.item_id != self.loaded_item() {
            return None;
        }
        let now_server = self.conn.server_ms(self.now)?;
        let room = Target {
            position_ms: pb.expected_position_ms(now_server),
            playing: pb.is_playing(),
            room_speed: pb.speed,
        };
        let mut target = sppy_sync::player_target(room, self.settings.offset_ms);
        if let Some(end) = self.loaded_media().and_then(Media::end) {
            target.position_ms = target.position_ms.min(end);
        }
        Some(target)
    }

    /// The room's state changed: an answer to my request lets the player follow again.
    pub(crate) fn follow_on_playback(&mut self) {
        // A seek still under way was not aimed at where the room is now.
        self.follow.controller.forget_seek();
        if let (Some((req, _)), Some(pb)) = (self.follow.room.awaiting, &self.conn.playback)
            && let Some(cause) = pb.cause
            && Some(cause.participant_id) == self.conn.me
            && cause.req_id == req
        {
            self.follow.room.awaiting = None;
        }
        self.expire_undo();
        self.follow_a_stop();
    }

    /// What was said while my connection was down is only in the Welcome. For a newcomer,
    /// participants may be numbered anew.
    pub(crate) fn follow_before_welcome(&mut self, room: &RoomState, resumed: bool) {
        if std::mem::take(&mut self.follow.room.on_its_own) {
            self.follow.controller.catch_up_now(self.now);
            // Nor is an end its user went to one the room has come to.
            if let Some(m) = self.media_mut() {
                m.ended_before = true;
            }
        }
        if resumed {
            self.follow_on_room(room);
        } else {
            self.follow.room.stop = None;
        }
    }

    /// The room stops for participants who are behind, or goes on.
    pub(crate) fn follow_a_stop(&mut self) {
        let wait = self.conn.playback.as_ref().and_then(|pb| pb.wait());
        let wait = wait.filter(|w| w.reason == WaitReason::Stalled);
        let before = self.follow.room.stop.take();
        let Some(wait) = wait else {
            // It went on without me: it does not stop again for the same lag.
            if before.is_some_and(|stop| stop.playing_on) {
                self.follow.controller.catch_up_now(self.now);
            }
            return;
        };
        let named = |pid: &ParticipantId| wait.waiting_for.contains(pid);
        let laggards: Vec<ParticipantId> = match (before, &self.conn.room) {
            (Some(stop), _) => stop.laggards.into_iter().filter(named).collect(),
            // Waited for although their player has what it needs: they are behind.
            (None, Some(room)) if room.lag_policy == LagPolicy::FollowSlowest => room
                .participants
                .iter()
                .filter(|p| named(&p.id) && p.status == PlayerReport::Ready)
                .map(|p| p.id)
                .collect(),
            _ => Vec::new(),
        };
        let playing_on = self.conn.me.is_some_and(|me| laggards.contains(&me))
            && self.still_playing_on()
            && self.behind_ms().is_some_and(|behind| behind > AS_GOOD_AS_THERE_MS);
        self.follow.room.stop = Some(Stop { laggards, playing_on });
    }

    /// How far my player is behind the room; `None` if it is not.
    fn behind_ms(&self) -> Option<u64> {
        let target = self.target()?;
        target.position_ms.checked_sub(self.player_position()?).filter(|behind| *behind > 0)
    }

    /// Whether my player still has a part to play before it is where the room stands, and
    /// the room still waits for that.
    fn still_playing_on(&self) -> bool {
        let wait = self.conn.playback.as_ref().and_then(|pb| pb.wait());
        self.catch_up() != CatchUp::Off
            && wait.is_some_and(|w| w.reason == WaitReason::Stalled && w.then_play)
            && self.conn.room.as_ref().is_some_and(|r| r.lag_policy == LagPolicy::FollowSlowest)
            && self.behind_ms().is_some_and(|behind| behind <= MAX_WAITED_LAG_MS)
    }

    /// Someone the room has stopped for has arrived.
    pub(crate) fn follow_on_room(&mut self, new: &RoomState) {
        let status = |room: &RoomState, pid| {
            room.participants.iter().find(|p| p.id == pid).map(|p| p.status.clone())
        };
        let (Some(old), Some(stop)) = (&self.conn.room, &mut self.follow.room.stop) else {
            return;
        };
        stop.laggards.retain(|pid| {
            status(old, *pid) != Some(PlayerReport::Stalled)
                || status(new, *pid) == Some(PlayerReport::Stalled)
        });
    }

    pub(crate) fn follow_on_denied(&mut self, req: ReqId) {
        if self.follow.room.awaiting.is_some_and(|(r, _)| r == req) {
            self.follow.room.awaiting = None;
        }
    }

    /// A command that never ran leaves no echo to wait for.
    pub(crate) fn follow_command_failed(&mut self, cmd: &PlayerCmd) {
        let op = match *cmd {
            PlayerCmd::Load { .. } => PendingOp::Load,
            PlayerCmd::Play => PendingOp::Pause(false),
            PlayerCmd::Pause => PendingOp::Pause(true),
            PlayerCmd::Seek(target_ms) => PendingOp::Seek { target_ms },
            PlayerCmd::SetSpeed(speed) => PendingOp::Speed(speed),
            PlayerCmd::SetTrackLanguages(_) | PlayerCmd::Osd { .. } => return,
        };
        self.follow.echo.withdraw(op);
    }

    /// See [`NO_LENGTH_MS`].
    fn forget_length_played_past(&mut self) {
        let Some(now_server) = self.conn.server_ms(self.now) else { return };
        let Some(pb) = &self.conn.playback else { return };
        if pb.item_id != self.loaded_item() {
            return;
        }
        let room_ms = pb.expected_position_ms(now_server);
        if let Some(m) = self.media_mut()
            && m.duration_ms.is_some_and(|d| {
                room_ms >= d.saturating_add(NO_LENGTH_MS)
                    && m.pos_ms > d.saturating_add(PAST_THE_END_MS)
            })
        {
            m.duration_ms = None;
        }
    }

    pub(crate) fn follow_on_tick(&mut self) {
        self.forget_length_played_past();
        self.expire_undo();
        let now = self.now;
        // The right may be gone by now.
        if !self.controls_room() {
            self.follow.room.held_seek = None;
        }
        if let Some(position_ms) = self.follow.room.held_seek
            && let Some(req) = self.seek_room(position_ms)
        {
            self.follow.room.awaiting = Some((req, now));
        }
        let heard = self.follow.room.heard_ms;
        if self.follow.room.awaiting.is_some_and(|(_, asked)| {
            now > asked + if heard >= asked { AWAIT_REPLY_MS } else { AWAIT_SILENT_MS }
        }) {
            self.follow.room.awaiting = None;
        }
        self.follow_room();
    }

    /// Bring the player to where the room is: on every tick, and at once when the room
    /// starts, stops or jumps, as a start that waits for the next tick is up to a tick late.
    pub(crate) fn follow_room(&mut self) {
        let now = self.now;
        if self.follow.room.awaiting.is_some()
            || self.follow.room.on_its_own
            // The player is where the user took it, not yet where the room is.
            || self.follow.room.held_seek.is_some()
            || !self.player.is_open()
        {
            return;
        }
        let Some(m) = self.loaded_media() else { return };
        // The player cannot move while buffering; long stalls are the server's business.
        if now < m.foreign_jump_until || m.buffering {
            return;
        }
        let observed = Observed { position_ms: m.position(now), paused: m.paused, speed: m.speed };
        let measured_at = m.drift_at_ms;
        let Some(mut target) = self.target() else { return };
        let catch_up = self.catch_up();
        self.follow.controller.set_catch_up(catch_up);
        let waits =
            self.conn.room.as_ref().is_some_and(|r| r.lag_policy == LagPolicy::FollowSlowest);
        self.follow
            .controller
            .set_room_waits(waits.then_some(FOLLOW_SLOWEST_MS + 1..=MAX_WAITED_LAG_MS));
        // Once there, or too far off, it stands with the room like any other.
        if !self.still_playing_on() {
            self.follow.stand_with_the_room();
        }
        if self.follow.playing_on() {
            target.position_ms = observed.position_ms;
            target.playing = true;
        }
        // A player left alone is no measure for the room.
        if catch_up == CatchUp::Off
            && let Some(m) = self.media_mut()
        {
            m.drift_ms = None;
        }
        if catch_up != CatchUp::Off
            && target.playing
            && !self.follow.playing_on()
            && now.saturating_sub(measured_at) >= DRIFT_REPORT_MS
            && let Some(m) = self.media_mut()
        {
            m.drift_at_ms = now;
            m.drift_ms = Some(sppy_sync::difference_ms(observed.position_ms, target.position_ms));
        }
        for c in self.follow.controller.update(now, &target, &observed) {
            self.apply_correction(c);
        }
    }

    /// Unless it is to be left alone.
    pub(crate) fn pause_player(&mut self) {
        if self.settings.catch_up == CatchUp::Off {
            return;
        }
        self.apply_correction(Correction::Pause);
    }

    fn apply_correction(&mut self, c: Correction) {
        let (op, cmd) = match c {
            Correction::SetSpeed(speed) => (PendingOp::Speed(speed), PlayerCmd::SetSpeed(speed)),
            Correction::Seek { position_ms } => {
                // It is on its way: what was measured is over before a ping could tell it.
                if let Some(m) = self.media_mut() {
                    m.drift_ms = None;
                }
                (PendingOp::Seek { target_ms: position_ms }, PlayerCmd::Seek(position_ms))
            }
            Correction::Pause => (PendingOp::Pause(true), PlayerCmd::Pause),
            Correction::Play => (PendingOp::Pause(false), PlayerCmd::Play),
        };
        self.follow.echo.issued(self.now, op);
        self.player_cmd(cmd);
    }

    /// A jump in the room can be taken back for a while, unless it was my own undo.
    pub(crate) fn follow_offer_undo(
        &mut self,
        actor: Option<ParticipantId>,
        from_ms: u64,
        to_ms: u64,
    ) {
        let Some(item_id) = self.current_item_id() else { return };
        if actor.is_some()
            && actor == self.conn.me
            && self.follow.room.undoing.take() == Some(to_ms)
        {
            self.follow.room.undo = None;
            return;
        }
        let by = match (&self.conn.room, actor) {
            (Some(room), Some(a)) => nickname(room, a),
            _ => "someone".into(),
        };
        let seek = UndoSeek { item_id, back_to_ms: from_ms, to_ms, by };
        self.follow.room.undo = Some(Undo { seek, since_ms: self.now });
    }

    /// An undo is offered for a while, and only on the item it was made on.
    fn expire_undo(&mut self) {
        let current = self.current_item_id();
        self.follow.room.undo.take_if(|u| {
            Some(u.seek.item_id) != current || self.now.saturating_sub(u.since_ms) > UNDO_WINDOW_MS
        });
    }

    pub(crate) fn undo_seek(&mut self) {
        if let Some(Undo { seek: undo, .. }) = self.follow.room.undo.take()
            && Some(undo.item_id) == self.current_item_id()
        {
            self.follow.room.undoing = Some(undo.back_to_ms);
            let position_ms = undo.back_to_ms;
            self.request(Action::Seek { position_ms });
        }
    }

    pub(crate) fn follow_forget_server(&mut self) {
        self.follow.room = InRoom::default();
    }
}

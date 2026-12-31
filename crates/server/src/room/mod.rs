//! Pure room state machine (spec §4.9). No I/O: time is passed in, effects are returned.

mod delays;
mod gate;
mod lag;
mod participants;
mod permissions;
mod persist;
mod playback;
mod playlist;
mod stage;
mod status;

use std::collections::{HashMap, VecDeque};

use sppy_proto::{
    Action, Cause, ChatMessage, ClientMsg, CloseReason, ControlMode, ErrorCode, Event, FileId,
    Item, ItemId, LagPolicy, NoticeAction, Participant, ParticipantId, PlaybackState, PlayerReport,
    ProgressEntry, Repeat, Report, ReqId, RoomId, RoomSettings, RoomState, RunId, ServerMsg, Stage,
    Welcome,
};

pub use participants::{JoinRequest, JoinRole, Joined};
pub use persist::PersistedState;
use playback::PlaybackCmd;
pub use playlist::FileInfo;
use stage::StageEvent;

use crate::rate::TokenBucket;

/// The playlist is saved and sent to everyone on every change of it, so it has a size limit.
const MAX_PLAYLIST_ITEMS: usize = 1000;
/// Bytes of text (links, titles, subtitles: [`item_bytes`]) in the playlist, which everyone gets
/// whole with each change: room for a thousand ordinary links, not for a thousand of the
/// longest allowed.
const MAX_PLAYLIST_BYTES: usize = 1 << 20;
#[cfg(test)]
const MAX_URL_CHARS: usize = sppy_common::weblink::MAX_LINK_CHARS;
/// Chat messages a participant may send at once; after that one per [`CHAT_REFILL_MS`].
const CHAT_BURST: u32 = 10;
const CHAT_REFILL_MS: u64 = 1000;
/// Changes of the playlist a participant may make at once; after that one per
/// [`CHANGE_REFILL_MS`]. Each goes to everyone, so they are kept far below the message rate.
pub(crate) const CHANGE_BURST: u32 = 20;
const CHANGE_REFILL_MS: u64 = 300;
/// Reports about the own player a participant may send at once; after that one per
/// [`REPORT_REFILL_MS`], with the last one kept until then.
pub(crate) const REPORT_BURST: u32 = 20;
pub(crate) const REPORT_REFILL_MS: u64 = 300;
/// Playback commands (play, pause, seek, speed) a participant may give at once; after that
/// one per [`PLAYBACK_REFILL_MS`]. Each moves every player in the room.
pub(crate) const PLAYBACK_BURST: u32 = 10;
pub(crate) const PLAYBACK_REFILL_MS: u64 = 200;
/// Times a participant may come back (resume) at once; after that once per
/// [`RESUME_REFILL_MS`]. Each sends it the whole state, the library with it.
pub(crate) const RESUME_BURST: u32 = 10;
pub(crate) const RESUME_REFILL_MS: u64 = 2_000;
/// Guests who may join at once; after that one per [`JOIN_REFILL_MS`]. Counted for the
/// room, as one who leaves and joins again is a new participant each time.
pub(crate) const JOIN_BURST: u32 = 20;
pub(crate) const JOIN_REFILL_MS: u64 = 1_000;
/// Texts players report (a failure, a link's title) are cut to this many characters.
pub(crate) const MAX_REPORTED_CHARS: usize = 200;
/// Messages the server cannot read that cost a participant its place: this many...
const PROTOCOL_ERRORS: usize = 3;
/// ...within this long.
const PROTOCOL_ERROR_WINDOW_MS: u64 = 60_000;
/// A reported length beyond this is no length; nor is a position beyond it on an item of
/// unknown length.
const MAX_REPORTED_DURATION_MS: u64 = 24 * 3600 * 1000;

/// Static room configuration, derived from the server config.
#[derive(Debug, Clone)]
pub struct RoomConfig {
    /// Which room of the server this is.
    pub room_id: RoomId,
    pub max_participants: usize,
    pub resume_grace_ms: u64,
    pub settings: RoomSettings,
    /// Sent to everyone who joins.
    pub motd: Option<String>,
}

/// Something the I/O layer must do after the room handled an input.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Send {
        to: ParticipantId,
        msg: ServerMsg,
    },
    Broadcast {
        msg: ServerMsg,
    },
    /// To everyone but `than`, who has it already.
    TellOthers {
        than: ParticipantId,
        msg: ServerMsg,
    },
    Close {
        to: ParticipantId,
        reason: CloseReason,
    },
    Persist,
}

#[derive(Debug, Clone)]
struct Member {
    info: Participant,
    session_token: String,
    /// The token it last came back with, still good until its client shows it got the new
    /// one ([`Room::confirm_session`]): the Welcome that carries it may be lost.
    previous_token: Option<String>,
    disconnected_at: Option<u64>,
    chat_rate: TokenBucket,
    change_rate: TokenBucket,
    /// Of the link and the folders: each writes a file. Apart from the playlist's, so that a
    /// host who has just cleared it can still change the link.
    server_change_rate: TokenBucket,
    playback_rate: TokenBucket,
    report_rate: TokenBucket,
    /// When its connections sent something the server could not read, lately.
    protocol_errors: Vec<u64>,
    /// The item whose length this participant's player raised since it opened it (once
    /// per opening).
    lengthened: Option<ItemId>,
    /// The item everyone was told this participant went over to streaming for (once per
    /// item, however often its reports go back and forth).
    fell_back: Option<ItemId>,
    resume_rate: TokenBucket,
    run: PerRun,
}

/// What the room knows of a participant in the current run of an item. The next one begins
/// with nothing of it: whatever is only true of a run belongs here.
#[derive(Debug, Clone, Default)]
struct PerRun {
    /// The last report over the limit: applied once the limit allows.
    pending_report: Option<Report>,
    /// Where the room was when their player reached the end, while it stands there. Counts
    /// only without a server duration. Played again from earlier, the item is not over
    /// before the room gets there.
    ended_at: Option<u64>,
    /// Since when their player has been buffering, as far as the room holds that against
    /// them: not while they are away, nor once it was told to go on all the same.
    stalled_since: Option<u64>,
    /// How the item arrives, as their client last told.
    progress: Option<ProgressEntry>,
    /// When it did.
    told_drift_at: Option<u64>,
    /// How often they held the room up.
    delays: u32,
    /// Since when the stall last counted among them went on: one stall is one delay.
    counted_stall: Option<u64>,
    /// Someone in control was told of them.
    delays_told: bool,
}

impl Member {
    /// Another item starts, or the same from the beginning. A closed player stays closed
    /// (and inactive).
    fn start_over(&mut self) {
        self.run = PerRun::default();
        self.info.ready = false;
        if self.info.status != PlayerReport::Closed {
            self.info.status = PlayerReport::Loading;
        }
    }
}

/// The whole pure state of the single room.
#[derive(Debug, Clone)]
pub struct Room {
    config: RoomConfig,
    members: Vec<Member>,
    next_participant_id: u64,
    join_rate: TokenBucket,
    control_mode: ControlMode,
    lag_policy: LagPolicy,
    /// A new item also waits for everyone to press Ready.
    ready_check: bool,
    repeat: Repeat,
    playlist: Vec<Item>,
    next_item_id: u64,
    catalog: HashMap<FileId, FileInfo>,
    /// How many items have been started so far: the number of the current run.
    run: RunId,
    /// Items nobody could open since one was chosen or played to its end: with everything
    /// repeated, each is tried once.
    tried: Vec<ItemId>,
    /// Changed only by [`Room::go`].
    stage: Stage,
    /// The current item; `None` only in [`Stage::Empty`].
    item_id: Option<ItemId>,
    /// Where the item was at `at_server_ms`.
    position_ms: u64,
    at_server_ms: u64,
    speed: f64,
    /// The request behind the last change of the playback.
    cause: Option<Cause>,
    chat: VecDeque<ChatMessage>,
    progress_dirty: bool,
    /// See [`Room::check_slow_start`].
    last_one: Option<delays::LastOne>,
    last_progress_ms: Option<u64>,
    /// Statuses or Ready changed: the room goes to everyone with the next tick, once.
    room_dirty: bool,
    /// Items players' reports changed: each goes out with the next tick, once.
    items_dirty: Vec<ItemId>,
    /// Set while the room waits for participants who were behind.
    lag_stop: Option<lag::LagStop>,
    /// When the last such wait ended.
    lag_stopped_at: Option<u64>,
    /// Since when nobody here is connected.
    deserted_since: Option<u64>,
}

impl Room {
    pub fn new(config: RoomConfig) -> Room {
        Room {
            config,
            members: Vec::new(),
            next_participant_id: 1,
            join_rate: TokenBucket::new(0, JOIN_BURST, JOIN_REFILL_MS),
            control_mode: ControlMode::Everyone,
            lag_policy: LagPolicy::default(),
            ready_check: false,
            repeat: Repeat::Off,
            playlist: Vec::new(),
            next_item_id: 1,
            catalog: HashMap::new(),
            run: RunId(0),
            tried: Vec::new(),
            stage: Stage::Empty,
            item_id: None,
            position_ms: 0,
            at_server_ms: 0,
            speed: 1.0,
            cause: None,
            chat: VecDeque::new(),
            progress_dirty: false,
            last_one: None,
            last_progress_ms: None,
            room_dirty: false,
            items_dirty: Vec::new(),
            lag_stop: None,
            lag_stopped_at: None,
            deserted_since: None,
        }
    }

    /// Snapshot of the room as sent to clients.
    pub fn state(&self) -> RoomState {
        RoomState {
            room_id: self.config.room_id.clone(),
            participants: self.members.iter().map(|m| m.info.clone()).collect(),
            control_mode: self.control_mode,
            lag_policy: self.lag_policy,
            ready_check: self.ready_check,
            repeat: self.repeat,
            settings: self.config.settings,
        }
    }

    pub fn config(&self) -> &RoomConfig {
        &self.config
    }

    pub fn playlist(&self) -> &[Item] {
        &self.playlist
    }

    /// The playback as clients are told it.
    pub fn playback(&self) -> PlaybackState {
        PlaybackState {
            run: self.run,
            item_id: self.item_id,
            stage: self.stage.clone(),
            position_ms: self.position_ms,
            at_server_ms: self.at_server_ms,
            speed: self.speed,
            cause: self.cause,
        }
    }

    /// Where the item is at `now_ms`.
    fn expected_position_ms(&self, now_ms: u64) -> u64 {
        self.playback().expected_position_ms(now_ms)
    }

    pub fn is_host(&self, pid: ParticipantId) -> bool {
        self.member(pid).is_some_and(|m| m.info.is_host)
    }

    /// Session tokens of all current (possibly disconnected) participants, with whose each is.
    pub fn session_tokens(&self) -> impl Iterator<Item = (&str, ParticipantId)> {
        self.members.iter().flat_map(|m| {
            std::iter::once(&m.session_token)
                .chain(&m.previous_token)
                .map(|t| (t.as_str(), m.info.id))
        })
    }

    /// Whether a session token belongs to a current (possibly disconnected) participant.
    pub fn session_valid(&self, session_token: &str) -> bool {
        self.session_tokens().any(|(t, _)| t == session_token)
    }

    /// Periodic housekeeping (every 250 ms from the I/O layer).
    pub fn tick(&mut self, now_ms: u64) -> Vec<Effect> {
        let mut effects = self.apply_pending_reports(now_ms);
        if std::mem::take(&mut self.room_dirty) {
            effects.push(self.broadcast_room());
        }
        for id in std::mem::take(&mut self.items_dirty) {
            effects.extend(self.broadcast_item(id));
        }
        effects.extend(self.expire_disconnected(now_ms));
        effects.extend(self.check_slow_start(now_ms));
        effects.extend(self.check_stalls(now_ms));
        effects.extend(self.check_lag_stop(now_ms));
        effects.extend(self.stop_for_laggards(now_ms));
        effects.extend(self.flush_progress(now_ms));
        effects.extend(self.check_item_end(now_ms));
        effects
    }

    /// One of `pid`'s connections sent something the server could not read (that connection
    /// is closed). After [`PROTOCOL_ERRORS`] within [`PROTOCOL_ERROR_WINDOW_MS`] its place
    /// goes too: its session no longer resumes, only the invite link lets it in again.
    pub fn protocol_error(&mut self, now_ms: u64, pid: ParticipantId) -> Vec<Effect> {
        let Some(m) = self.member_mut(pid) else { return Vec::new() };
        m.protocol_errors.retain(|t| now_ms.saturating_sub(*t) < PROTOCOL_ERROR_WINDOW_MS);
        m.protocol_errors.push(now_ms);
        if m.protocol_errors.len() < PROTOCOL_ERRORS {
            return Vec::new();
        }
        self.leave(now_ms, pid)
    }

    /// Handle a room-level message from `pid`.
    pub fn command(&mut self, now_ms: u64, pid: ParticipantId, msg: ClientMsg) -> Vec<Effect> {
        match msg {
            ClientMsg::Command { req_id, run, action } => match self.admit(now_ms, pid, &action) {
                // It was on its way when another item started.
                Ok(()) if run.is_some_and(|run| run != self.run) => {
                    self.denied(pid, req_id, ErrorCode::RunOver)
                }
                Ok(()) => self.act(now_ms, pid, req_id, action),
                Err(code) => self.denied(pid, req_id, code),
            },
            ClientMsg::Report(report) => self.report(now_ms, pid, report),
            ClientMsg::Ping { telemetry: Some(telemetry), .. } => {
                self.telemetry(now_ms, pid, telemetry)
            }
            // Over the limit, chat is dropped: the app shows only what the room has.
            ClientMsg::Chat { text } => {
                if self.member_mut(pid).is_some_and(|m| m.chat_rate.try_take(now_ms)) {
                    self.chat(pid, text)
                } else {
                    Vec::new()
                }
            }
            // The connection's own business.
            ClientMsg::Hello { .. } | ClientMsg::Ping { .. } | ClientMsg::Bye => Vec::new(),
        }
    }

    /// Do what `pid` asked for and may ask for.
    fn act(
        &mut self,
        now_ms: u64,
        pid: ParticipantId,
        req_id: ReqId,
        action: Action,
    ) -> Vec<Effect> {
        match action {
            Action::Play { position_ms } => {
                self.playback_command(now_ms, pid, req_id, PlaybackCmd::Play(position_ms))
            }
            Action::Pause { position_ms } => {
                self.playback_command(now_ms, pid, req_id, PlaybackCmd::Pause(position_ms))
            }
            Action::Seek { position_ms } => {
                self.playback_command(now_ms, pid, req_id, PlaybackCmd::Seek(position_ms))
            }
            Action::SetSpeed { speed } => {
                self.playback_command(now_ms, pid, req_id, PlaybackCmd::SetSpeed(speed))
            }
            Action::PlaylistAdd { sources, after } => {
                self.playlist_add(now_ms, pid, req_id, sources, after)
            }
            Action::PlaylistRemove { item_id } => {
                self.playlist_remove(now_ms, pid, req_id, item_id)
            }
            Action::PlaylistMove { item_id, after } => {
                self.playlist_move(pid, req_id, item_id, after)
            }
            Action::PlaylistSelect { item_id } => {
                self.playlist_select(now_ms, pid, req_id, item_id)
            }
            Action::PlaylistShuffle => self.playlist_shuffle(now_ms, pid),
            Action::SetWatched { item_id, watched } => {
                self.set_watched(pid, req_id, item_id, watched)
            }
            Action::SetRepeat { repeat } => self.set_repeat(pid, repeat),
            Action::StartWithoutWaiting => self.start_without_waiting(now_ms, pid, req_id),
            Action::SetWait { participant_id, wait } => {
                self.set_wait(now_ms, pid, req_id, participant_id, wait)
            }
            Action::SetControlMode { mode } => self.set_control_mode(pid, mode),
            Action::SetLagPolicy { policy } => self.set_lag_policy(pid, policy),
            Action::SetReadyCheck { on } => self.set_ready_check(now_ms, pid, on),
            Action::SetCanControl { participant_id, allowed } => {
                self.set_can_control(pid, req_id, participant_id, allowed)
            }
            Action::Kick { participant_id } => self.kick(now_ms, pid, req_id, participant_id),
            // The hub carries these out: they are about the server, not the room.
            Action::RotateInvite
            | Action::RescanLibrary
            | Action::AddMediaFolder { .. }
            | Action::RemoveMediaFolder { .. } => {
                self.denied(pid, req_id, ErrorCode::InvalidRequest)
            }
        }
    }

    /// `Denied` followed by a resync of playback and room, to `pid` only.
    pub fn denied(&self, pid: ParticipantId, req_id: ReqId, code: ErrorCode) -> Vec<Effect> {
        vec![
            Effect::Send { to: pid, msg: ServerMsg::Denied { req_id, code } },
            Effect::Send { to: pid, msg: ServerMsg::Playback(self.playback()) },
            Effect::Send { to: pid, msg: ServerMsg::Room(self.state()) },
        ]
    }

    /// Participants who can block the room: see [`sppy_proto::Participant::takes_part`].
    fn counted(&self) -> Vec<ParticipantId> {
        self.members.iter().map(|m| m.info.id).filter(|pid| self.counts(*pid)).collect()
    }

    /// Whether the room reckons with `pid` when it decides anything: whom a start or a stall
    /// waits for, whom it stops for, who must have reached the end.
    fn counts(&self, pid: ParticipantId) -> bool {
        self.member(pid).is_some_and(|m| m.info.takes_part())
    }

    /// Whether an item is watched, but only by those the room was told not to wait for: then
    /// nothing holds it up. With every player closed it does wait, for one to open.
    fn only_unwaited_watch(&self) -> bool {
        self.counted().is_empty() && self.members.iter().any(|m| m.info.is_watching())
    }

    /// Every change of the playback state goes through here. Drift measured against the old
    /// state would be shown until the next measurement, so it is forgotten.
    fn playback_changed(&mut self) {
        for e in self.members.iter_mut().filter_map(|m| m.run.progress.as_mut()) {
            self.progress_dirty |= e.drift_ms.take().is_some();
        }
    }

    /// Nothing known of the run before counts in the one that starts.
    fn start_over(&mut self) {
        self.members.iter_mut().for_each(Member::start_over);
        self.progress_dirty = false;
        self.last_one = None;
    }

    /// The current item's duration as the server read it from the file, if it could.
    fn server_duration(&self) -> Option<u64> {
        self.catalog.get(self.current_item()?.source.file_id()?)?.duration_ms
    }

    fn current_item(&self) -> Option<&Item> {
        let id = self.item_id?;
        self.playlist.iter().find(|i| i.item_id == id)
    }

    fn member(&self, pid: ParticipantId) -> Option<&Member> {
        self.members.iter().find(|m| m.info.id == pid)
    }

    fn member_mut(&mut self, pid: ParticipantId) -> Option<&mut Member> {
        self.members.iter_mut().find(|m| m.info.id == pid)
    }

    fn welcome(&self, pid: ParticipantId) -> Effect {
        let m = self.member(pid).expect("welcome for existing member");
        Effect::Send {
            to: pid,
            msg: ServerMsg::Welcome(Welcome {
                participant_id: pid,
                session_token: m.session_token.clone(),
                room: self.state(),
                playlist: self.playlist.clone(),
                playback: self.playback(),
                chat_history: self.chat.iter().cloned().collect(),
                motd: self.config.motd.clone(),
            }),
        }
    }

    fn broadcast_room(&self) -> Effect {
        Effect::Broadcast { msg: ServerMsg::Room(self.state()) }
    }

    fn broadcast_playlist(&self) -> Effect {
        Effect::Broadcast { msg: ServerMsg::Playlist { items: self.playlist.clone() } }
    }

    /// One item whose details changed, if it is still in the playlist.
    fn broadcast_item(&self, id: ItemId) -> Option<Effect> {
        let item = self.playlist.iter().find(|i| i.item_id == id)?.clone();
        Some(Effect::Broadcast { msg: ServerMsg::ItemChanged { item } })
    }

    /// Send `id` with the next tick (once, however many changes it gets until then).
    fn item_changed(&mut self, id: ItemId) {
        if !self.items_dirty.contains(&id) {
            self.items_dirty.push(id);
        }
    }

    fn notice(actor: Option<ParticipantId>, action: NoticeAction) -> Effect {
        Effect::Broadcast { msg: ServerMsg::Event(Event::Notice { actor, action }) }
    }

    #[cfg(test)]
    pub(crate) fn test_set_status(&mut self, pid: ParticipantId, status: sppy_proto::PlayerReport) {
        self.member_mut(pid).unwrap().info.status = status;
    }

    #[cfg(test)]
    pub(crate) fn test_set_can_control(&mut self, pid: ParticipantId, allowed: bool) {
        self.member_mut(pid).unwrap().info.can_control = allowed;
    }
}

#[cfg(test)]
mod random_tests;
#[cfg(test)]
mod tests;

/// What an item adds to the size of the playlist message: its link, its title and its
/// subtitles, each with about [`SUBTITLE_FIELDS`] around its text.
fn item_bytes(item: &Item) -> usize {
    let link = match &item.source {
        sppy_proto::Source::Url { url } => url.len(),
        sppy_proto::Source::File { file_id } => file_id.0.len(),
    };
    let subtitle = |s: &sppy_proto::Subtitle| {
        SUBTITLE_FIELDS + s.ext.len() + s.label.as_ref().map_or(0, String::len)
    };
    link + item.title.len() + item.subtitles.iter().map(subtitle).sum::<usize>()
}

const SUBTITLE_FIELDS: usize = 40;

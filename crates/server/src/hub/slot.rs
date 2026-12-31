//! One room of the hub: its tokens, its participants' connections and its saving.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;

use sppy_proto::{CloseReason, ParticipantId, ReqId, ServerMsg};
use tokio::sync::mpsc;

use super::{HubInput, Seat};
use crate::outbound::{Encoded, Outbound};
use crate::room::{Effect, Room, RoomConfig};
use crate::{rooms, tokens};

/// How long a save may take before the log tells of it.
const SAVE_TOLD_AFTER_MS: u64 = 30_000;
const SAVE_MIN_INTERVAL_MS: u64 = 5_000;
const SAVE_PLAYING_INTERVAL_MS: u64 = 10_000;

/// Tokens shared between the hub and the server handle.
#[derive(Clone)]
pub struct SharedTokens {
    pub host: String,
    pub invite: Arc<RwLock<String>>,
}

/// What the command line may have changed in a room's directory, as read from the disk.
pub struct Files {
    /// See [`tokens::stamp`].
    stamp: Option<Vec<u8>>,
    /// The room was removed.
    gone: bool,
    /// See [`rooms::is_new`].
    new: bool,
}

impl Files {
    fn read(dir: &Path) -> Files {
        let stamp = tokens::stamp(dir);
        let gone = !dir.join(tokens::TOKENS_FILE).is_file();
        Files { stamp, gone, new: rooms::is_new(dir) }
    }
}

/// Reads a room's [`Files`] on a thread of its own: the disk may not answer.
struct Watcher {
    ask: std::sync::mpsc::Sender<()>,
    files: std::sync::mpsc::Receiver<Files>,
    asked: bool,
    /// What is being read may be older than what the slot knows already.
    outdated: bool,
}

impl Watcher {
    fn start(dir: PathBuf) -> std::io::Result<Watcher> {
        let (ask, asked) = std::sync::mpsc::channel();
        let (tx, files) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("watch".into())
            .spawn(move || while asked.recv().is_ok() && tx.send(Files::read(&dir)).is_ok() {})?;
        Ok(Watcher { ask, files, asked: false, outdated: false })
    }

    /// What was read since the last call, if it is done; then they are read again.
    fn next(&mut self) -> Option<Files> {
        let read = if self.asked { self.files.try_recv().ok() } else { None };
        if self.asked && read.is_none() {
            return None;
        }
        self.asked = self.ask.send(()).is_ok();
        read.filter(|_| !std::mem::take(&mut self.outdated))
    }
}

/// One room with its tokens, its participants' connections and its saving.
pub struct RoomSlot {
    pub room: Room,
    /// Its tokens and state live here.
    pub dir: PathBuf,
    pub tokens: SharedTokens,
    /// The tokens file as last read ([`tokens::stamp`]): the command line may change it.
    tokens_stamp: Option<Vec<u8>>,
    /// [`rooms::is_new`] would mean that the room was removed and added again.
    marked_if_new: bool,
    /// Removed from the command line while the server runs: nobody joins it any more and
    /// nothing is saved for it. It keeps its place, so that the other rooms' seats stay.
    pub closed: bool,
    pub conns: HashMap<ParticipantId, (u64, Outbound)>,
    /// Participants whose queue is full, to be let go ([`RoomSlot::drop_overflowed`]).
    overflowed: Vec<ParticipantId>,
    dirty: bool,
    /// The last try, also one that failed.
    last_save_ms: Option<u64>,
    pub save_failed: bool,
    /// The save under way: whether it was made (see [`RoomSlot::saved`]). One at a time.
    saving: Option<std::sync::mpsc::Receiver<std::io::Result<bool>>>,
    /// Who asked for new invite links; the first one's is being made if `making_link`. One at
    /// a time: each reads the tokens file and writes it anew.
    pub links_wanted: VecDeque<(Seat, ReqId)>,
    making_link: Option<JoinHandle<()>>,
    watcher: Option<Watcher>,
}

impl RoomSlot {
    pub fn new(room: Room, dir: PathBuf, tokens: SharedTokens) -> RoomSlot {
        let tokens_stamp = tokens::stamp(&dir);
        RoomSlot {
            room,
            dir,
            tokens,
            tokens_stamp,
            marked_if_new: false,
            closed: false,
            conns: HashMap::new(),
            overflowed: Vec::new(),
            dirty: false,
            last_save_ms: None,
            save_failed: false,
            saving: None,
            links_wanted: VecDeque::new(),
            making_link: None,
            watcher: None,
        }
    }

    pub fn invite(&self) -> String {
        self.tokens.invite.read().expect("invite lock").clone()
    }

    /// Whether a guest may join with `token`. Not with the old link while a new one is being
    /// made: whoever was just removed from the room would be back with it.
    pub fn invites(&self, token: &str) -> bool {
        self.links_wanted.is_empty() && tokens::token_eq(token, &self.invite())
    }

    /// Whether `seat`'s connection is still its participant's.
    pub fn holds(&self, seat: Seat) -> bool {
        self.conns.get(&seat.pid).is_some_and(|(conn, _)| *conn == seat.conn)
    }

    pub fn hosts(&self) -> Vec<ParticipantId> {
        self.conns.keys().copied().filter(|pid| self.room.is_host(*pid)).collect()
    }

    pub fn send(&mut self, to: ParticipantId, msg: ServerMsg) {
        if let Some((_, out)) = self.conns.get(&to)
            && out.try_send_msg(&msg).is_err()
        {
            self.overflowed.push(to);
        }
    }

    /// To everyone in the room but `except`.
    pub fn broadcast(&mut self, msg: &ServerMsg, except: Option<ParticipantId>) {
        // Encoded once: everyone's copy shares the buffer.
        let encoded = Encoded::new(msg);
        for (pid, (_, out)) in self.conns.iter().filter(|(pid, _)| Some(**pid) != except) {
            if out.try_send(encoded.clone()).is_err() {
                self.overflowed.push(*pid);
            }
        }
    }

    pub fn apply(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Send { to, msg } => self.send(to, msg),
                Effect::Broadcast { msg } => self.broadcast(&msg, None),
                Effect::TellOthers { than, msg } => self.broadcast(&msg, Some(than)),
                Effect::Close { to, reason } => {
                    if let Some((_, out)) = self.conns.remove(&to) {
                        // Best effort: a full queue is closed all the same.
                        let _ = out.try_send_msg(&ServerMsg::Closing { reason });
                    }
                }
                Effect::Persist => self.dirty = true,
            }
        }
    }

    /// Look for changes the command line made while the server runs, without waiting for the
    /// disk: what one call has read is taken up by a later one.
    pub fn watch_files(&mut self, removable: bool) {
        if self.closed {
            self.watcher = None;
            return;
        }
        if self.watcher.is_none() {
            // Tried again at the next tick.
            self.watcher = Watcher::start(self.dir.clone()).ok();
        }
        if let Some(files) = self.watcher.as_mut().and_then(Watcher::next) {
            self.take_up(files, removable);
        }
    }

    /// The same, waiting for the disk: before the server stops.
    pub fn check_files(&mut self, removable: bool) {
        self.take_up_now(Files::read(&self.dir), removable);
    }

    /// Take up what was read just now: what the watcher may still be reading is older.
    fn take_up_now(&mut self, files: Files, removable: bool) {
        if let Some(watcher) = &mut self.watcher {
            watcher.outdated = watcher.asked;
        }
        self.take_up(files, removable);
    }

    /// Take up changes the command line made: new tokens (the old links no longer let anyone
    /// in; those in the room stay), or the room removed, and maybe added again: then it is
    /// another one, opened like any new room. The main room is not `removable`.
    fn take_up(&mut self, Files { stamp, gone, new }: Files, removable: bool) {
        if self.closed {
            return;
        }
        let changed = stamp != self.tokens_stamp;
        let another = changed && self.marked_if_new && new;
        if removable && (gone || another) {
            tracing::info!("room {} removed; closing it", self.room.state().room_id.0);
            for (_, (_, out)) in self.conns.drain() {
                let _ =
                    out.try_send_msg(&ServerMsg::Closing { reason: CloseReason::ServerShutdown });
            }
            self.room = Room::new(self.room.config().clone());
            self.closed = true;
            self.dirty = false;
            self.links_wanted.clear();
            return;
        }
        if !changed {
            return;
        }
        self.tokens_stamp = stamp;
        let Some(stamp) = &self.tokens_stamp else {
            if !gone {
                tracing::warn!("cannot read the tokens in {}", self.dir.display());
            }
            return;
        };
        let fresh = match tokens::from_stamp(stamp) {
            Ok(tokens) => tokens,
            Err(e) => {
                tracing::warn!("cannot read the new tokens: {e}");
                return;
            }
        };
        if fresh.host != self.tokens.host {
            tracing::info!("new host token taken up");
            self.tokens.host = fresh.host;
        }
        if fresh.invite != self.invite() {
            tracing::info!("new invite token taken up");
            *self.tokens.invite.write().expect("invite lock") = fresh.invite.clone();
            for h in self.hosts() {
                self.send(h, ServerMsg::InviteToken { token: fresh.invite.clone() });
            }
        }
    }

    /// Make the next invite link asked for, unless one is being made. On a thread of its own,
    /// like a save; `hub` is told with `LinkMade`.
    pub fn make_link(&mut self, hub: &mpsc::UnboundedSender<HubInput>) {
        if self.making_link.is_some() {
            return;
        }
        let Some(&(seat, req_id)) = self.links_wanted.front() else { return };
        let (dir, stamp, hub) = (self.dir.clone(), self.tokens_stamp.clone(), hub.clone());
        let tell = move |made, files| {
            let _ = hub.send(HubInput::LinkMade { seat, req_id, made, files });
        };
        let told = tell.clone();
        let started = std::thread::Builder::new().name("link".into()).spawn(move || {
            // Removed meanwhile, and maybe added again: not the same room any more.
            let made = match tokens::stamp(&dir) == stamp {
                true => tokens::rotate_invite(&dir).map(|_| true),
                false => Ok(false),
            };
            told(made, Some(Files::read(&dir)));
        });
        match started {
            Ok(making) => self.making_link = Some(making),
            Err(e) => tell(Err(e.into()), None),
        }
    }

    /// `Ok(false)`: the tokens had changed before; once they are taken up, it is tried again.
    /// `files`: as they are after that; `removable` as in [`RoomSlot::take_up`].
    pub fn link_made(
        &mut self,
        seat: Seat,
        req_id: ReqId,
        made: Result<bool, crate::ServerError>,
        files: Option<Files>,
        removable: bool,
    ) -> Result<(), crate::ServerError> {
        // This room was opened anew where the one that asked was.
        if self.links_wanted.front() != Some(&(seat, req_id)) {
            return Ok(());
        }
        self.making_link = None;
        if !matches!(made, Ok(false)) {
            self.links_wanted.pop_front();
        }
        if let Some(files) = files {
            // Tells the hosts.
            self.take_up_now(files, removable);
        }
        made.map(|_| ())
    }

    pub fn wait_for_link(&mut self) {
        if let Some(making) = self.making_link.take() {
            let _ = making.join();
        }
    }

    /// Let go of the participants who do not read: dropping their queue ends their
    /// connection, and the room keeps their place for a resume, as after any drop.
    pub fn drop_overflowed(&mut self, now: u64) {
        while let Some(pid) = self.overflowed.pop() {
            if self.conns.remove(&pid).is_some() {
                tracing::info!(participant = pid.0, "not reading; disconnecting");
                let effects = self.room.disconnected(now, pid);
                self.apply(effects);
            }
        }
    }

    /// Debounced save: on change at most every 5 s; every 10 s while playing (position).
    pub fn maybe_save(&mut self, now: u64) {
        if self.closed {
            return;
        }
        if self.is_saving() {
            let since = self.last_save_ms.map_or(0, |t| now.saturating_sub(t));
            if since >= SAVE_TOLD_AFTER_MS && !std::mem::replace(&mut self.save_failed, true) {
                tracing::error!("the disk does not answer: {} is not saved", self.dir.display());
            }
            return;
        }
        let since = self.last_save_ms.map(|t| now.saturating_sub(t));
        let due = match since {
            None => self.dirty,
            Some(since) => {
                (self.dirty && since >= SAVE_MIN_INTERVAL_MS)
                    || (self.room.playback().is_playing() && since >= SAVE_PLAYING_INTERVAL_MS)
            }
        };
        if due {
            self.start_save(now);
        }
    }

    /// Save and wait for it: the last one, before the server stops. `removable` as in
    /// [`RoomSlot::take_up`].
    pub fn save(&mut self, now: u64, removable: bool) {
        if self.closed {
            return;
        }
        self.wait_for_save();
        // The command line may have changed the tokens since they were last looked at.
        for _ in 0..2 {
            self.start_save(now);
            if self.wait_for_save() {
                return;
            }
            self.check_files(removable);
            if self.closed {
                return;
            }
        }
        tracing::error!("cannot save the room in {}: its tokens change", self.dir.display());
    }

    /// On a thread of its own: a slow disk must hold up neither this room nor the others.
    fn start_save(&mut self, now: u64) {
        self.last_save_ms = Some(now);
        self.dirty = false;
        let (dir, stamp) = (self.dir.clone(), self.tokens_stamp.clone());
        let state = self.room.persisted(now);
        let (tx, rx) = std::sync::mpsc::channel();
        let started = std::thread::Builder::new().name("save".into()).spawn(move || {
            // Removed meanwhile, and maybe added again: not the same room any more.
            let same = tokens::stamp(&dir) == stamp;
            let saved = if same { crate::persist::save_state(&dir, &state) } else { Ok(()) };
            let _ = tx.send(saved.map(|()| same));
        });
        match started {
            Ok(_) => self.saving = Some(rx),
            Err(e) => self.saved(Err(e)),
        }
    }

    /// Whether the save that ran, if any, was right to be made: `false` if the tokens have
    /// changed (see [`RoomSlot::saved`]).
    fn wait_for_save(&mut self) -> bool {
        let Some(saving) = self.saving.take() else { return true };
        let result = saving.recv().unwrap_or_else(|e| Err(std::io::Error::other(e)));
        let same = !matches!(result, Ok(false));
        self.saved(result);
        same
    }

    /// Whether a save still runs; the result of one that ended is taken up.
    fn is_saving(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;
        let Some(saving) = &self.saving else { return false };
        let result = match saving.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return true,
            Err(e @ TryRecvError::Disconnected) => Err(std::io::Error::other(e)),
        };
        self.saving = None;
        self.saved(result);
        false
    }

    /// A save ended. `Ok(false)`: the tokens have changed, which the next tick looks into.
    fn saved(&mut self, result: std::io::Result<bool>) {
        match result {
            Ok(true) => self.save_failed = false,
            Ok(false) => self.dirty = true,
            Err(e) => {
                self.dirty = true;
                // Said once, not at every try until the disk has room again.
                if std::mem::replace(&mut self.save_failed, true) {
                    tracing::debug!("still cannot save the room: {e}");
                } else {
                    tracing::error!("cannot save the room in {}: {e}", self.dir.display());
                }
            }
        }
    }
}

/// A room from its directory: its tokens and its saved state.
pub fn open_room(
    dir: &std::path::Path,
    config: RoomConfig,
) -> Result<RoomSlot, crate::ServerError> {
    // In this order: if it is removed and added again from here on, the slot shows it.
    let stamp = tokens::stamp(dir);
    // The main room is never added; its directory is the owner's.
    let marked_if_new = config.room_id != sppy_proto::RoomId::main() && rooms::opened(dir);
    let (t, _) = tokens::load_or_create(dir)?;
    let room = match crate::persist::load_state(dir) {
        Some(saved) => Room::restore(config, saved),
        None => Room::new(config),
    };
    let shared = SharedTokens { host: t.host, invite: Arc::new(RwLock::new(t.invite)) };
    let mut slot = RoomSlot::new(room, dir.to_path_buf(), shared);
    slot.tokens_stamp = stamp;
    slot.marked_if_new = marked_if_new;
    Ok(slot)
}

#[cfg(test)]
pub mod tests {
    use sppy_proto::{RoomId, RoomSettings};

    use super::*;
    use crate::room::{JoinRequest, JoinRole};

    pub fn room_config(name: &str) -> RoomConfig {
        RoomConfig {
            room_id: RoomId(name.into()),
            max_participants: 8,
            resume_grace_ms: 60_000,
            settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
            motd: None,
        }
    }

    /// The link a read had before a new one was made must not come back.
    #[test]
    fn what_was_read_before_a_change_of_the_slots_own_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let (ask, _asked) = std::sync::mpsc::channel();
        let (tx, files) = std::sync::mpsc::channel();
        let mut watcher = Watcher { ask, files, asked: false, outdated: false };
        assert!(watcher.next().is_none(), "asked only now");
        watcher.outdated = true;
        assert!(watcher.next().is_none(), "still reading");
        tx.send(Files::read(dir.path())).unwrap();
        assert!(watcher.next().is_none(), "read before the change");
        tx.send(Files::read(dir.path())).unwrap();
        assert!(watcher.next().is_some(), "read after it");
    }

    /// The data directory is the owner's: only `room add` leaves a file `new`, elsewhere.
    #[test]
    fn opening_the_main_room_deletes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("new"), "mine").unwrap();
        open_room(dir.path(), room_config(rooms::MAIN)).unwrap();
        assert!(dir.path().join("new").is_file());
    }

    /// A marker that could not be taken away says nothing about a later change of the links.
    #[cfg(unix)]
    #[test]
    fn a_marker_that_stays_does_not_close_the_room_when_its_links_change() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        rooms::add(data.path(), "movies").unwrap();
        let dir = rooms::room_dir(data.path(), "movies");
        let allow = |mode| {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(0o500);
        let mut slot = open_room(&dir, room_config("movies")).unwrap();
        allow(0o700);
        if !rooms::is_new(&dir) {
            return; // As root nothing is refused.
        }
        let fresh = tokens::rotate_invite(&dir).unwrap();
        slot.check_files(true);
        assert!(!slot.closed);
        assert_eq!(slot.invite(), fresh.invite);
    }

    /// Two changes within one tick of the file system's clock have the same time, and the file
    /// the same size.
    #[test]
    fn new_links_are_taken_up_whatever_the_time_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        tokens::load_or_create(dir.path()).unwrap();
        let mut slot = open_room(dir.path(), room_config(rooms::MAIN)).unwrap();
        let path = dir.path().join(tokens::TOKENS_FILE);
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        let fresh = tokens::rotate_invite(dir.path()).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(time).unwrap();
        slot.check_files(false);
        assert_eq!(slot.invite(), fresh.invite);
    }

    /// Held by each test in which a save fails. `tracing` asks only the thread that comes to a
    /// log line first whether anyone listens: another test would silence it for the one that
    /// reads the log.
    static FAILING_SAVES: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub fn failing_saves() -> std::sync::MutexGuard<'static, ()> {
        FAILING_SAVES.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A full disk stays full for a while: tried again as often as other saves, not four
    /// times a second, each time with a line in the log.
    #[test]
    fn a_save_that_failed_is_tried_again_later() {
        let _alone = failing_saves();
        let dir = tempfile::tempdir().unwrap();
        let mut slot = open_room(dir.path(), room_config(rooms::MAIN)).unwrap();
        // A folder in the way: nothing can be renamed over it.
        let state = dir.path().join("state.json");
        std::fs::create_dir_all(state.join("x")).unwrap();
        // Its tokens have just been made.
        slot.check_files(false);
        slot.dirty = true;
        slot.maybe_save(1_000);
        slot.wait_for_save();
        std::fs::remove_dir_all(&state).unwrap();
        slot.maybe_save(1_250);
        slot.wait_for_save();
        assert!(!state.exists(), "tried again at the next tick");
        slot.maybe_save(1_000 + SAVE_MIN_INTERVAL_MS);
        slot.wait_for_save();
        assert!(state.is_file());
    }

    /// The hub's one task serves all rooms: a disk that takes its time must not stop them.
    #[cfg(unix)]
    #[test]
    fn a_slow_disk_does_not_hold_up_the_room() {
        let dir = tempfile::tempdir().unwrap();
        let mut slot = open_room(dir.path(), room_config(rooms::MAIN)).unwrap();
        // Its tokens have just been made.
        slot.check_files(false);
        // A save looks at them first, and whoever reads a named pipe waits for a writer.
        let file = dir.path().join(tokens::TOKENS_FILE);
        let tokens = std::fs::read(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&file).status().unwrap().success());
        slot.dirty = true;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            slot.maybe_save(1_000);
            // A change made while the disk is busy is saved after that.
            slot.dirty = true;
            slot.maybe_save(1_000 + SAVE_MIN_INTERVAL_MS);
            assert_eq!(slot.last_save_ms, Some(1_000), "two saves at once");
            let _ = tx.send(slot);
        });
        let mut slot =
            rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the save is waited for");
        std::fs::write(&file, &tokens).unwrap();
        std::fs::remove_file(&file).unwrap();
        std::fs::write(&file, &tokens).unwrap();
        slot.save(20_000, false);
        assert!(dir.path().join("state.json").is_file());
        assert!(!slot.dirty);
    }

    /// A room is removed, and maybe added again, while its last save waits for the disk.
    #[test]
    fn a_late_save_does_not_go_into_the_room_added_after_it() {
        let data = tempfile::tempdir().unwrap();
        rooms::add(data.path(), "movies").unwrap();
        let dir = rooms::room_dir(data.path(), "movies");
        let mut slot = open_room(&dir, room_config("movies")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        slot.start_save(0);
        slot.wait_for_save();
        assert!(!dir.exists(), "the room is back");
        rooms::add(data.path(), "movies").unwrap();
        slot.start_save(1);
        slot.wait_for_save();
        assert!(!dir.join("state.json").exists(), "the old room's playlist is in the new one");
    }

    /// The command line makes new links between the last look at the tokens and the last save.
    #[test]
    fn the_last_save_is_made_although_the_tokens_have_just_changed() {
        let data = tempfile::tempdir().unwrap();
        rooms::add(data.path(), "movies").unwrap();
        for name in [rooms::MAIN, "movies"] {
            let dir = rooms::room_dir(data.path(), name);
            let mut slot = open_room(&dir, room_config(name)).unwrap();
            slot.check_files(name != rooms::MAIN);
            tokens::rotate_invite(&dir).unwrap();
            slot.save(1, name != rooms::MAIN);
            assert!(dir.join("state.json").is_file(), "{name}");
        }
    }

    /// Nothing would be told of a disk that never answers.
    #[cfg(unix)]
    #[test]
    fn a_save_that_does_not_end_is_told_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut slot = open_room(dir.path(), room_config(rooms::MAIN)).unwrap();
        let (_tx, rx) = std::sync::mpsc::channel();
        slot.saving = Some(rx);
        slot.last_save_ms = Some(1_000);
        slot.maybe_save(1_000 + SAVE_TOLD_AFTER_MS - 1);
        assert!(!slot.save_failed);
        slot.maybe_save(1_000 + SAVE_TOLD_AFTER_MS);
        assert!(slot.save_failed);
    }

    #[tokio::test]
    async fn a_broadcast_is_encoded_once_for_everyone() {
        let config = room_config(rooms::MAIN);
        let mut room = Room::new(config);
        let mut join = |nick: &str| {
            let request = JoinRequest {
                nickname: nick.into(),
                role: JoinRole::Guest,
                session_token: format!("t-{nick}"),
            };
            room.join(0, request).unwrap().participant_id
        };
        let (a, b) = (join("a"), join("b"));
        let tokens = SharedTokens { host: "h".into(), invite: Arc::new(RwLock::new("i".into())) };
        let mut slot = RoomSlot::new(room, PathBuf::new(), tokens);
        let (out_a, mut in_a) = crate::outbound::channel();
        let (out_b, mut in_b) = crate::outbound::channel();
        slot.conns.insert(a, (1, out_a));
        slot.conns.insert(b, (2, out_b));
        let msg = ServerMsg::InviteToken { token: "x".repeat(1000) };
        slot.apply(vec![Effect::Broadcast { msg }]);
        let (got_a, got_b) = (in_a.recv().await.unwrap(), in_b.recv().await.unwrap());
        assert_eq!(got_a.text().as_str().as_ptr(), got_b.text().as_str().as_ptr());
    }

    /// A participant whose messages pile up unread is let go: the room counts it as
    /// disconnected (it may resume), and its queue no longer grows.
    #[test]
    fn a_full_queue_disconnects_its_participant() {
        let config = room_config(rooms::MAIN);
        let mut room = Room::new(config);
        let request =
            JoinRequest { nickname: "s".into(), role: JoinRole::Guest, session_token: "t".into() };
        let pid = room.join(0, request).unwrap().participant_id;
        let tokens = SharedTokens { host: "h".into(), invite: Arc::new(RwLock::new("i".into())) };
        let mut slot = RoomSlot::new(room, PathBuf::new(), tokens);
        let (out, _unread) = crate::outbound::with_limits(2, crate::outbound::MAX_BYTES);
        slot.conns.insert(pid, (1, out));
        let msg = ServerMsg::InviteToken { token: "x".into() };
        slot.apply((0..3).map(|_| Effect::Broadcast { msg: msg.clone() }).collect());
        slot.drop_overflowed(10);
        assert!(slot.conns.is_empty());
        let me = slot.room.state().participants.into_iter().find(|p| p.id == pid).unwrap();
        assert!(!me.connected);
    }
}

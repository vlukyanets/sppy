//! The room actor: one task owns the server's rooms and every participant's outbound
//! channel. The rooms share the library; the main room's host is the server's admin.

use sppy_common::config::MediaRoot;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use sppy_common::folders;
use sppy_proto::{
    Action, Auth, ClientMsg, CloseReason, ErrorCode, FolderAdding, LibraryNode, MediaFolder,
    MediaFolderProblem, ParticipantId, ServerMsg,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::clock::ServerClock;
use crate::library::{FingerprintCache, LibraryKey, OutsideLinks, is_empty};
use crate::looks::{Looks, Seen};
use crate::media::SharedMedia;
use crate::room::{Effect, FileInfo, JoinRequest, JoinRole, Joined, Room, RoomConfig};
use crate::scanner::{Metadata, Scanned, Scanner};
use crate::{rooms, tokens};

const TICK: Duration = Duration::from_millis(250);
/// How long a save may take before the log tells of it.
const SAVE_TOLD_AFTER_MS: u64 = 30_000;
const SAVE_MIN_INTERVAL_MS: u64 = 5_000;
const SAVE_PLAYING_INTERVAL_MS: u64 = 10_000;
/// Rooms added while the server runs are looked for at most this often: every wrong
/// token would make the server read the rooms folder.
const ROOMS_LOOKUP_MS: u64 = 1_000;

use crate::outbound::Encoded;
pub use crate::outbound::Outbound;

/// A participant of one of the rooms on one connection: the room's index in the hub, their
/// id there, and the connection. After a resume on another connection, the old one's last
/// messages may still come; they are not the participant's any more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seat {
    pub room: usize,
    pub pid: ParticipantId,
    pub conn: u64,
}

/// The main room: the first, always there.
const MAIN: usize = 0;

pub enum HubInput {
    Join {
        auth: Auth,
        nickname: String,
        conn_id: u64,
        out: Outbound,
        reply: oneshot::Sender<Result<Seat, ServerMsg>>,
    },
    Msg {
        seat: Seat,
        msg: ClientMsg,
    },
    Disconnected {
        seat: Seat,
    },
    /// The client spoke on this connection after its Welcome, so it has the session token
    /// that came with it.
    Spoke {
        seat: Seat,
    },
    /// The connection sent something the server could not read and was closed.
    ProtocolError {
        seat: Seat,
    },
    Bye {
        seat: Seat,
    },
    Shutdown {
        done: oneshot::Sender<()>,
    },
    /// A (re)scan with fingerprints ended (`None`: it failed); one older than the last
    /// asked for is dropped.
    LibraryUpdated {
        generation: u64,
        scanned: Option<Scanned>,
    },
    /// A folder a scan had left out answers after all.
    FolderBack,
    /// There is something in a shared folder that was empty, or there was a while ago and it
    /// may still be being filled.
    FolderFilled,
    /// The pause after a scan that missed something is over.
    RescanDue,
    /// The embedding app replaced the shared folders.
    SetMediaFolders(Vec<MediaRoot>),
    /// A shared folder being looked at has not answered in time; it still may.
    FolderSilent {
        path: PathBuf,
    },
    /// The look at a shared folder is over; `None` if it failed.
    FolderLooked {
        path: PathBuf,
        seen: Option<Seen>,
    },
    /// A folder the host wants to add was looked at.
    FolderChecked {
        wanted: NewFolder,
        /// The folders shared when it was: it must not be one of them.
        among: Vec<MediaRoot>,
        found: Result<(MediaRoot, Seen), MediaFolderProblem>,
    },
}

enum FolderChange {
    Add { path: PathBuf, name: Option<String> },
    Remove { name: String },
}

/// A folder the host asked to add.
pub struct NewFolder {
    seat: Seat,
    req_id: sppy_proto::ReqId,
    path: PathBuf,
    name: Option<String>,
}

/// The shared folders and how they may change.
pub struct Folders {
    pub roots: Vec<MediaRoot>,
    /// What becomes of links that lead out of them.
    pub links: crate::library::OutsideLinks,
    /// The host may change them over the protocol.
    pub editable: bool,
    /// Which folders the host may add.
    pub adding: Adding,
    /// Where changes made by the host are saved.
    pub config_file: Option<PathBuf>,
    /// Tests: wait this long before hashing.
    pub hash_delay_ms: u64,
    /// What the ids of their files are derived with.
    pub key: crate::library::LibraryKey,
}

/// Which folders of this machine the host may add over the protocol.
#[derive(Clone)]
pub enum Adding {
    Anywhere,
    Within(PathBuf),
    NoMediaRoot,
}

/// Tokens shared between the hub and the server handle.
#[derive(Clone)]
pub struct SharedTokens {
    pub host: String,
    pub invite: Arc<RwLock<String>>,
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
    closed: bool,
    conns: HashMap<ParticipantId, (u64, Outbound)>,
    /// Participants whose queue is full, to be let go ([`RoomSlot::drop_overflowed`]).
    overflowed: Vec<ParticipantId>,
    dirty: bool,
    /// The last try, also one that failed.
    last_save_ms: Option<u64>,
    save_failed: bool,
    /// The save under way: whether it was made (see [`RoomSlot::saved`]). One at a time.
    saving: Option<std::sync::mpsc::Receiver<std::io::Result<bool>>>,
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
        }
    }

    fn invite(&self) -> String {
        self.tokens.invite.read().expect("invite lock").clone()
    }

    /// Whether `seat`'s connection is still its participant's.
    fn holds(&self, seat: Seat) -> bool {
        self.conns.get(&seat.pid).is_some_and(|(conn, _)| *conn == seat.conn)
    }

    fn hosts(&self) -> Vec<ParticipantId> {
        self.conns.keys().copied().filter(|pid| self.room.is_host(*pid)).collect()
    }

    fn send(&mut self, to: ParticipantId, msg: ServerMsg) {
        self.send_encoded(to, Encoded::new(&msg));
    }

    fn send_encoded(&mut self, to: ParticipantId, msg: Encoded) {
        if let Some((_, out)) = self.conns.get(&to)
            && out.try_send(msg).is_err()
        {
            self.overflowed.push(to);
        }
    }

    /// To everyone in the room but `except`.
    fn broadcast(&mut self, msg: &ServerMsg, except: Option<ParticipantId>) {
        self.broadcast_encoded(&Encoded::new(msg), except);
    }

    /// Everyone's copy shares the buffer.
    fn broadcast_encoded(&mut self, encoded: &Encoded, except: Option<ParticipantId>) {
        for (pid, (_, out)) in self.conns.iter().filter(|(pid, _)| Some(**pid) != except) {
            if out.try_send(encoded.clone()).is_err() {
                self.overflowed.push(*pid);
            }
        }
    }

    fn apply(&mut self, effects: Vec<Effect>) {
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

    /// Take up changes the command line made while the server runs: new tokens (the old
    /// links no longer let anyone in; those in the room stay), or the room removed, and
    /// maybe added again: then it is another one, opened like any new room.
    fn watch_files(&mut self, removable: bool) {
        if self.closed {
            return;
        }
        let stamp = tokens::stamp(&self.dir);
        let changed = stamp != self.tokens_stamp;
        let gone = !self.dir.join(tokens::TOKENS_FILE).is_file();
        let another = changed && self.marked_if_new && rooms::is_new(&self.dir);
        if removable && (gone || another) {
            tracing::info!("room {} removed; closing it", self.room.state().room_id.0);
            for (_, (_, out)) in self.conns.drain() {
                let _ =
                    out.try_send_msg(&ServerMsg::Closing { reason: CloseReason::ServerShutdown });
            }
            self.room = Room::new(self.room.config().clone());
            self.closed = true;
            self.dirty = false;
            return;
        }
        if !changed {
            return;
        }
        self.tokens_stamp = stamp;
        let fresh = match tokens::load(&self.dir) {
            Ok(Some(t)) => t,
            Ok(None) => return,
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

    /// Let go of the participants who do not read: dropping their queue ends their
    /// connection, and the room keeps their place for a resume, as after any drop.
    fn drop_overflowed(&mut self, now: u64) {
        while let Some(pid) = self.overflowed.pop() {
            if self.conns.remove(&pid).is_some() {
                tracing::info!(participant = pid.0, "not reading; disconnecting");
                let effects = self.room.disconnected(now, pid);
                self.apply(effects);
            }
        }
    }

    /// Debounced save: on change at most every 5 s; every 10 s while playing (position).
    fn maybe_save(&mut self, now: u64) {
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
    /// [`RoomSlot::watch_files`].
    fn save(&mut self, now: u64, removable: bool) {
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
            self.watch_files(removable);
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

pub struct Hub {
    /// The main room first.
    slots: Vec<RoomSlot>,
    clock: ServerClock,
    /// The library cache and the other rooms live here.
    data_dir: PathBuf,
    /// For rooms added while the server runs (`sppy-server room add`).
    room_config: RoomConfig,
    media: Arc<SharedMedia>,
    /// The library as it was last sent. It can take megabytes: made once for everyone.
    library_msg: Option<Encoded>,
    folders: Folders,
    scanner: Scanner,
    scan_generation: u64,
    /// A scan runs. Another one waits for it: at once they would hash the same files again
    /// and write the fingerprint cache through the same temporary file.
    scanning: bool,
    /// A scan was asked for while one ran: it starts when that one ends.
    scan_wanted: bool,
    /// The last scan has not seen all there is: something does not answer, or is not there.
    missed: bool,
    /// How many scans in a row were made for that.
    rescans: u32,
    /// The pause before the next of them goes on.
    rescan_waits: bool,
    /// The first pause.
    rescan_pause: Duration,
    /// Looks now and then into the shared folders the last scan found empty.
    empty_folders: JoinSet<()>,
    /// A shared folder that was empty is being filled ([`Hub::scan_until_filled`]).
    filling: bool,
    filling_pause: JoinSet<()>,
    /// The shared folders are looked at apart from the rooms: one that does not answer must
    /// not stop them.
    looks: Looks,
    /// What the last looks found; a folder not looked at yet is taken to be there.
    seen: HashMap<PathBuf, Seen>,
    /// The folders being looked at, and whether to look once more after that. One that does
    /// not answer holds one thread, not one more each time it is asked for.
    looking: HashMap<PathBuf, bool>,
    /// A folder to add is being looked at.
    checking: bool,
    /// The folder changes asked for meanwhile: they are made in the order asked.
    changes: VecDeque<(Seat, sppy_proto::ReqId, FolderChange)>,
    self_tx: mpsc::UnboundedSender<HubInput>,
    /// When the rooms folder was last looked at for new rooms.
    rooms_looked_up: Option<u64>,
}

/// The library for the clients. One larger than they take would have them all leave the room,
/// again and again: they get an empty one then, and the room goes on.
fn encode_library(roots: Vec<LibraryNode>, max_bytes: usize) -> Encoded {
    let msg = Encoded::new(&ServerMsg::Library { roots });
    let bytes = msg.text().len();
    if bytes <= max_bytes {
        return msg;
    }
    tracing::error!(
        "the shared folders hold too many files to show: the list takes {} MiB, at most {} MiB \
         are possible. Share fewer folders.",
        bytes >> 20,
        max_bytes >> 20
    );
    Encoded::new(&ServerMsg::Library { roots: Vec::new() })
}

/// Before a scan that missed something is made again.
const RESCAN_PAUSE: Duration = Duration::from_secs(60);

/// The pause after `rescans` that did not help: longer and longer, as what is missed may be
/// away for good.
fn rescan_pause(first: Duration, rescans: u32) -> Duration {
    first * 2u32.pow(rescans.min(6))
}

/// A full scan, files read included (blocking). What was read is kept for the next one.
fn scan(
    scanner: &Scanner,
    key: &LibraryKey,
    roots: &[MediaRoot],
    links: OutsideLinks,
    data_dir: &Path,
) -> Scanned {
    let save = |cache: &FingerprintCache| {
        if let Err(e) = cache.save(data_dir) {
            tracing::warn!("cannot save fingerprint cache: {e}");
        }
    };
    let mut cache = FingerprintCache::load(data_dir);
    let before = cache.clone();
    let scanned = scanner.scan(key, roots, links, &mut cache, Metadata::Read(&save));
    // The files on a drive that does not answer are not gone.
    if scanned.complete {
        cache.forget_absent(scanned.library.files().map(|f| f.abs_path.as_path()));
    }
    if cache != before {
        save(&cache);
    }
    scanned
}

impl Hub {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        slots: Vec<RoomSlot>,
        clock: ServerClock,
        data_dir: PathBuf,
        room_config: RoomConfig,
        media: Arc<SharedMedia>,
        folders: Folders,
        scanner: Scanner,
        self_tx: mpsc::UnboundedSender<HubInput>,
    ) -> Hub {
        assert!(!slots.is_empty(), "the main room is always there");
        Hub {
            slots,
            clock,
            data_dir,
            room_config,
            media,
            library_msg: None,
            folders,
            scanner,
            scan_generation: 0,
            scanning: false,
            scan_wanted: false,
            missed: false,
            rescans: 0,
            rescan_waits: false,
            rescan_pause: RESCAN_PAUSE,
            empty_folders: JoinSet::new(),
            filling: false,
            filling_pause: JoinSet::new(),
            looks: Looks::default(),
            seen: HashMap::new(),
            looking: HashMap::new(),
            checking: false,
            changes: VecDeque::new(),
            self_tx,
            rooms_looked_up: None,
        }
    }

    /// Hash fingerprints / rescan in the background; the result comes back as `LibraryUpdated`.
    /// While a scan runs, its result is now out of date, and one more starts after it,
    /// however many were asked for meanwhile.
    pub fn spawn_scan(&mut self) {
        self.scan_generation += 1;
        self.scan_again();
    }

    /// One more scan of the same folders. What a scan running now finds is still good.
    fn scan_again(&mut self) {
        if self.scanning {
            self.scan_wanted = true;
        } else {
            self.start_scan();
        }
    }

    fn start_scan(&mut self) {
        self.scanning = true;
        let generation = self.scan_generation;
        let roots = self.folders.roots.clone();
        let links = self.folders.links;
        let key = self.folders.key.clone();
        let data_dir = self.data_dir.clone();
        let scanner = self.scanner.clone();
        let tx = self.self_tx.clone();
        let delay = Duration::from_millis(self.folders.hash_delay_ms);
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let scan =
                tokio::task::spawn_blocking(move || scan(&scanner, &key, &roots, links, &data_dir));
            let scanned =
                scan.await.inspect_err(|e| tracing::error!("library scan failed: {e}")).ok();
            let _ = tx.send(HubInput::LibraryUpdated { generation, scanned });
        });
    }

    /// A scan has ended, and `missed` something or not. What it missed may be back without
    /// anyone noticing, so it is made again after a pause.
    fn rescan_later(&mut self, missed: bool) {
        self.missed = missed;
        if !missed {
            self.rescans = 0;
        } else if !std::mem::replace(&mut self.rescan_waits, true) {
            let pause = rescan_pause(self.rescan_pause, self.rescans);
            let tx = self.self_tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(pause).await;
                let _ = tx.send(HubInput::RescanDue);
            });
        }
    }

    /// The place where a drive is mounted is an empty folder until it is: scan again once
    /// there is something in one of `folders`. Only they are looked at, so it costs next to
    /// nothing and the pause need not grow.
    fn watch_empty(&mut self, folders: Vec<PathBuf>) {
        // Ends the looks until now.
        self.empty_folders = JoinSet::new();
        for path in folders {
            let (looks, pause) = (self.looks.clone(), self.rescan_pause);
            let tx = self.self_tx.clone();
            self.empty_folders.spawn(async move {
                loop {
                    tokio::time::sleep(pause).await;
                    if !matches!(looks.at(&path, is_empty).await, Ok(true)) {
                        break;
                    }
                }
                let _ = tx.send(HubInput::FolderFilled);
            });
        }
    }

    /// Films may still be being copied into a folder that was empty: it is scanned until a
    /// scan finds what the one before it did.
    fn scan_until_filled(&mut self, changed: bool) {
        // Ends a pause begun before.
        self.filling_pause = JoinSet::new();
        self.filling &= changed;
        if self.filling {
            let (tx, pause) = (self.self_tx.clone(), self.rescan_pause);
            self.filling_pause.spawn(async move {
                tokio::time::sleep(pause).await;
                let _ = tx.send(HubInput::FolderFilled);
            });
        }
    }

    /// See which folders are there; the answers come back one by one, as `FolderLooked`.
    fn look_at_folders(&mut self) {
        let paths: HashSet<_> = self.folders.roots.iter().map(|r| r.path.clone()).collect();
        self.seen.retain(|path, _| paths.contains(path) || self.looking.contains_key(path));
        for path in paths {
            match self.looking.get_mut(&path) {
                Some(again) => *again = true,
                None => self.look_at_folder(path),
            }
        }
    }

    fn look_at_folder(&mut self, path: PathBuf) {
        let mut look = self.looks.at(&path, Seen::at);
        self.looking.insert(path.clone(), false);
        let wait = self.looks.wait(&path);
        let tx = self.self_tx.clone();
        tokio::spawn(async move {
            let seen = match tokio::time::timeout(wait, &mut look).await {
                Ok(seen) => seen,
                Err(_) => {
                    let _ = tx.send(HubInput::FolderSilent { path: path.clone() });
                    look.await
                }
            };
            let _ = tx.send(HubInput::FolderLooked { path, seen: seen.ok() });
        });
    }

    /// `None`: it does not answer, or the look failed.
    fn folder_seen(&mut self, path: PathBuf, seen: Option<Seen>) {
        let before = self.folders_msg();
        let last = self.seen.remove(&path);
        // The scans since it went have not seen its files.
        if seen.as_ref().is_some_and(|s| s.there) && last.as_ref().is_some_and(|s| !s.there) {
            self.scan_again();
        }
        let seen = seen.unwrap_or(Seen { there: false, real: last.and_then(|s| s.real) });
        self.seen.insert(path, seen);
        if self.folders_msg() != before {
            self.tell_folders();
        }
    }

    /// Make the folder changes asked for, up to one that has to wait for a look.
    fn make_changes(&mut self) {
        while !self.checking
            && let Some((seat, req_id, change)) = self.changes.pop_front()
        {
            if let Err(code) = self.check_change(seat) {
                self.deny(seat, req_id, code);
                continue;
            }
            match change {
                FolderChange::Add { path, name } => {
                    self.checking = true;
                    self.check_folder(NewFolder { seat, req_id, path, name });
                }
                FolderChange::Remove { name } => {
                    let mut roots = self.folders.roots.clone();
                    roots.retain(|r| r.name != name);
                    let problem = MediaFolderProblem::UnknownFolder;
                    let known = roots.len() != self.folders.roots.len();
                    let roots = known.then_some(roots).ok_or(ErrorCode::MediaFolder { problem });
                    self.change_folders(seat, req_id, roots);
                }
            }
        }
    }

    /// See whether the folder may be added; the answer comes back as `FolderChecked`. The
    /// folders already shared are not looked at: one that does not answer would keep all
    /// others from being added.
    fn check_folder(&self, wanted: NewFolder) {
        let among = self.folders.roots.clone();
        let adding = self.folders.adding.clone();
        let (name, roots) = (wanted.name.clone(), among.clone());
        let real: HashMap<PathBuf, PathBuf> =
            self.seen.iter().filter_map(|(p, s)| Some((p.clone(), s.real.clone()?))).collect();
        let check = self.looks.at(&wanted.path, move |path| {
            match &adding {
                Adding::Anywhere => {}
                Adding::Within(root) => folders::check_within(path, root)?,
                Adding::NoMediaRoot => return Err(MediaFolderProblem::NoMediaRoot),
            }
            let real = |p: &Path| real.get(p).cloned().unwrap_or_else(|| p.to_owned());
            let root = folders::new_folder_beside(&roots, path, name.as_deref(), real)?;
            Ok((root, Seen::at(path)))
        });
        let wait = self.looks.wait(&wanted.path);
        let tx = self.self_tx.clone();
        tokio::spawn(async move {
            let found = match tokio::time::timeout(wait, check).await {
                Ok(Ok(found)) => found,
                _ => {
                    tracing::warn!("cannot add {}: it does not answer", wanted.path.display());
                    Err(MediaFolderProblem::NotFound)
                }
            };
            let _ = tx.send(HubInput::FolderChecked { wanted, among, found });
        });
    }

    /// The host may have a new connection by now, or none: it is their folder all the same.
    fn folder_checked(
        &mut self,
        wanted: NewFolder,
        among: Vec<MediaRoot>,
        found: Result<(MediaRoot, Seen), MediaFolderProblem>,
    ) {
        // The embedding app has set others meanwhile.
        if among != self.folders.roots {
            self.check_folder(wanted);
            return;
        }
        let NewFolder { seat, req_id, .. } = wanted;
        let roots = self.check_change(seat).and_then(|()| {
            let (root, seen) = found?;
            self.seen.insert(root.path.clone(), seen);
            let mut roots = among;
            roots.push(root);
            Ok(roots)
        });
        self.change_folders(seat, req_id, roots);
        self.checking = false;
        self.make_changes();
    }

    pub async fn run(mut self, mut rx: mpsc::UnboundedReceiver<HubInput>) {
        self.look_at_folders();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                input = rx.recv() => match input {
                    Some(HubInput::Shutdown { done }) => {
                        self.shutdown();
                        let _ = done.send(());
                        return;
                    }
                    Some(input) => {
                        self.handle(input);
                        self.drop_overflowed();
                        self.sync_sessions();
                    }
                    None => return,
                },
                _ = tick.tick() => {
                    let now = self.clock.now_ms();
                    for (i, slot) in self.slots.iter_mut().enumerate() {
                        slot.watch_files(i != MAIN);
                    }
                    for slot in &mut self.slots {
                        let effects = slot.room.tick(now);
                        slot.apply(effects);
                        slot.maybe_save(now);
                    }
                    self.drop_overflowed();
                    self.sync_sessions();
                }
            }
        }
    }

    fn drop_overflowed(&mut self) {
        let now = self.clock.now_ms();
        for slot in &mut self.slots {
            slot.drop_overflowed(now);
        }
    }

    fn handle(&mut self, input: HubInput) {
        let now = self.clock.now_ms();
        match input {
            HubInput::Join { auth, nickname, conn_id, out, reply } => {
                match self.join(now, auth, nickname) {
                    Ok((room, Joined { participant_id, effects })) => {
                        // The client may ask for the media as soon as it has the Welcome.
                        self.sync_sessions();
                        let seat = Seat { room, pid: participant_id, conn: conn_id };
                        let slot = &mut self.slots[room];
                        // A resumed participant may still have a stale connection: replace it.
                        slot.conns.insert(participant_id, (conn_id, out));
                        let _ = reply.send(Ok(seat));
                        slot.apply(effects);
                        if slot.room.is_host(participant_id) {
                            slot.send(
                                participant_id,
                                ServerMsg::InviteToken { token: slot.invite() },
                            );
                            if room == MAIN {
                                let msg = self.folders_msg();
                                self.slots[MAIN].send(participant_id, msg);
                                self.look_at_folders();
                            }
                        }
                        // The server sends all state first: nobody asks for it.
                        let library = self.library_msg();
                        self.slots[room].send_encoded(participant_id, library);
                    }
                    Err(code) => {
                        let message = reject_message(&code);
                        let _ = reply.send(Err(ServerMsg::Reject { code, message }));
                    }
                }
            }
            HubInput::Msg { seat, msg } => {
                let Some(slot) = self.seated(seat) else { return };
                let pid = seat.pid;
                // The room checks its own requests; these are carried out here.
                let (req_id, action) = match msg {
                    ClientMsg::Command {
                        req_id,
                        action:
                            action @ (Action::RotateInvite
                            | Action::AddMediaFolder { .. }
                            | Action::RemoveMediaFolder { .. }
                            | Action::RescanLibrary),
                        ..
                    } => (req_id, action),
                    msg => {
                        let effects = slot.room.command(now, pid, msg);
                        slot.apply(effects);
                        return;
                    }
                };
                if let Err(code) = slot.room.admit(now, pid, &action) {
                    self.deny(seat, req_id, code);
                    return;
                }
                match action {
                    Action::RotateInvite => self.rotate_invite(seat, req_id),
                    Action::AddMediaFolder { path, name } => {
                        let change = FolderChange::Add { path: path.into(), name };
                        self.changes.push_back((seat, req_id, change));
                        self.make_changes();
                    }
                    Action::RemoveMediaFolder { name } => {
                        self.changes.push_back((seat, req_id, FolderChange::Remove { name }));
                        self.make_changes();
                    }
                    Action::RescanLibrary => {
                        if self.is_admin(seat) {
                            self.spawn_scan();
                        } else {
                            self.deny(seat, req_id, ErrorCode::NotHost);
                        }
                    }
                    _ => {}
                }
            }
            HubInput::ProtocolError { seat } => {
                let Some(slot) = self.seated(seat) else { return };
                let effects = slot.room.protocol_error(now, seat.pid);
                if !effects.is_empty() {
                    tracing::warn!(
                        room = seat.room,
                        participant = seat.pid.0,
                        "sent unreadable messages again and again; removed from the room"
                    );
                    slot.conns.remove(&seat.pid);
                }
                slot.apply(effects);
            }
            HubInput::Spoke { seat } => {
                let Some(slot) = self.seated(seat) else { return };
                slot.room.confirm_session(seat.pid);
            }
            HubInput::Disconnected { seat } => {
                let Some(slot) = self.seated(seat) else { return };
                slot.conns.remove(&seat.pid);
                let effects = slot.room.disconnected(now, seat.pid);
                slot.apply(effects);
            }
            HubInput::Bye { seat } => {
                let Some(slot) = self.seated(seat) else { return };
                slot.conns.remove(&seat.pid);
                let effects = slot.room.leave(now, seat.pid);
                slot.apply(effects);
            }
            HubInput::SetMediaFolders(roots) => self.set_folders(roots),
            HubInput::FolderSilent { path } => self.folder_seen(path, None),
            HubInput::FolderLooked { path, seen } => {
                let again = self.looking.remove(&path) == Some(true);
                if again && self.folders.roots.iter().any(|r| r.path == path) {
                    self.look_at_folder(path.clone());
                }
                self.folder_seen(path, seen);
            }
            HubInput::FolderChecked { wanted, among, found } => {
                self.folder_checked(wanted, among, found);
            }
            HubInput::FolderFilled => {
                self.filling = true;
                self.scan_again();
                self.look_at_folders();
            }
            HubInput::FolderBack => {
                self.scan_again();
                self.look_at_folders();
            }
            HubInput::RescanDue => {
                self.rescan_waits = false;
                // Something else may have brought a scan meanwhile that saw all.
                if self.missed {
                    self.rescans += 1;
                    self.scan_again();
                    self.look_at_folders();
                }
            }
            HubInput::LibraryUpdated { generation, scanned } => {
                self.scanning = false;
                if std::mem::take(&mut self.scan_wanted) {
                    self.start_scan();
                }
                let scanned = scanned.filter(|_| generation == self.scan_generation);
                let Some(Scanned { library: mut lib, silent, empty, complete }) = scanned else {
                    return;
                };
                self.rescan_later(!complete);
                self.watch_empty(empty);
                let mut library = self.media.library.write().expect("library lock");
                lib.keep_files(&silent, &library);
                let (infos, tree) = (lib.file_infos(), lib.tree());
                let files = |lib: &crate::library::Library| -> HashMap<PathBuf, _> {
                    lib.files().map(|f| (f.abs_path.clone(), (f.size, f.mtime))).collect()
                };
                let changed = files(&lib) != files(&library);
                *library = lib;
                drop(library);
                self.scan_until_filled(changed);
                self.publish_library(now, infos, tree);
            }
            HubInput::Shutdown { .. } => unreachable!("handled in run"),
        }
    }

    /// The room whose link carries `auth`, and the join to it. A token no room knows may
    /// belong to a room added since the start: the rooms are looked for once more.
    fn join(
        &mut self,
        now: u64,
        auth: Auth,
        nickname: String,
    ) -> Result<(usize, Joined), ErrorCode> {
        if let Auth::Resume { session_token } = &auth {
            for (i, slot) in self.slots.iter_mut().enumerate().filter(|(_, s)| !s.closed) {
                match slot.room.resume(now, session_token, tokens::generate_token()) {
                    Err(ErrorCode::SessionExpired) => continue,
                    other => return other.map(|joined| (i, joined)),
                }
            }
            return Err(ErrorCode::SessionExpired);
        }
        let found = |slots: &[RoomSlot], auth: &Auth| {
            slots.iter().enumerate().filter(|(_, s)| !s.closed).find_map(|(i, slot)| match auth {
                // A link carries one token: the host token in it makes you the host.
                Auth::Host { token } | Auth::Invite { token }
                    if tokens::token_eq(token, &slot.tokens.host) =>
                {
                    Some((i, JoinRole::Host))
                }
                Auth::Invite { token } if tokens::token_eq(token, &slot.invite()) => {
                    Some((i, JoinRole::Guest))
                }
                _ => None,
            })
        };
        let place = match found(&self.slots, &auth) {
            Some(place) => Some(place),
            None if self
                .rooms_looked_up
                .is_none_or(|t| now.saturating_sub(t) >= ROOMS_LOOKUP_MS) =>
            {
                self.rooms_looked_up = Some(now);
                self.open_new_rooms();
                found(&self.slots, &auth)
            }
            None => None,
        };
        let (i, role) = place.ok_or(ErrorCode::BadToken)?;
        let request = JoinRequest { nickname, role, session_token: tokens::generate_token() };
        self.slots[i].room.join(now, request).map(|joined| (i, joined))
    }

    /// Open the rooms added (`sppy-server room add`) since they were last looked for.
    fn open_new_rooms(&mut self) {
        for name in rooms::list(&self.data_dir) {
            let id = sppy_proto::RoomId(name.clone());
            let same = |s: &RoomSlot| s.room.state().room_id == id;
            if self.slots.iter().any(|s| same(s) && !s.closed) {
                continue;
            }
            let dir = rooms::room_dir(&self.data_dir, &name);
            match open_room(&dir, RoomConfig { room_id: id.clone(), ..self.room_config.clone() }) {
                Ok(mut slot) => {
                    // The others got it with the last scan; nobody is here to be told.
                    let files = self.media.library.read().expect("library lock").file_infos();
                    let _ = slot.room.set_library(self.clock.now_ms(), files);
                    tracing::info!("room {name} opened");
                    // A room removed and added again takes the place of the old one.
                    match self.slots.iter().position(same) {
                        Some(i) => self.slots[i] = slot,
                        None => self.slots.push(slot),
                    }
                }
                Err(e) => tracing::warn!("cannot open room {name}: {e}"),
            }
        }
    }

    /// The room `seat` is in, unless its connection is no longer its participant's.
    fn seated(&mut self, seat: Seat) -> Option<&mut RoomSlot> {
        self.slots.get_mut(seat.room).filter(|slot| slot.holds(seat))
    }

    /// The main room's host: changes the shared folders and rescans the library.
    fn is_admin(&self, seat: Seat) -> bool {
        seat.room == MAIN && self.slots[MAIN].room.is_host(seat.pid)
    }

    fn deny(&mut self, seat: Seat, req_id: sppy_proto::ReqId, code: ErrorCode) {
        let slot = &mut self.slots[seat.room];
        let effects = slot.room.denied(seat.pid, req_id, code);
        slot.apply(effects);
    }

    /// The admin may change folders only when the server allows it.
    fn check_change(&self, seat: Seat) -> Result<(), ErrorCode> {
        if !self.is_admin(seat) {
            return Err(ErrorCode::NotHost);
        }
        if !self.folders.editable {
            return Err(ErrorCode::MediaFolder { problem: MediaFolderProblem::ChangesDisabled });
        }
        Ok(())
    }

    /// Save the new folder list (if there is a config file), then use it.
    fn change_folders(
        &mut self,
        seat: Seat,
        req_id: sppy_proto::ReqId,
        roots: Result<Vec<MediaRoot>, ErrorCode>,
    ) {
        let saved = roots.and_then(|roots| match &self.folders.config_file {
            Some(file) => {
                let changed = folders::change_media_in_file(file, &self.folders.roots, &roots);
                changed.map(|()| roots).map_err(|e| {
                    tracing::error!("cannot change the folders in {}: {e}", file.display());
                    let problem = match e {
                        folders::ChangeError::NameTaken => MediaFolderProblem::NameTaken,
                        _ => MediaFolderProblem::CannotSave,
                    };
                    ErrorCode::MediaFolder { problem }
                })
            }
            None => Ok(roots),
        });
        match saved {
            Ok(roots) => self.set_folders(roots),
            Err(code) => self.deny(seat, req_id, code),
        }
    }

    fn set_folders(&mut self, roots: Vec<MediaRoot>) {
        tracing::info!("shared folders: {:?}", roots.iter().map(|r| &r.name).collect::<Vec<_>>());
        self.folders.roots = roots;
        // Before the scan, which can take minutes: a folder no longer shared is not served
        // meanwhile, and one renamed shows its new name. The scans running now are out of
        // date, their results dropped.
        self.spawn_scan();
        let left = {
            let mut lib = self.media.library.write().expect("library lock");
            lib.keep_roots(&self.folders.roots).then(|| (lib.file_infos(), lib.tree()))
        };
        // The folders first: the scan sends the library again only if it finds it changed.
        self.tell_folders();
        if let Some((infos, tree)) = left {
            self.publish_library(self.clock.now_ms(), infos, tree);
        }
        self.look_at_folders();
    }

    fn tell_folders(&mut self) {
        let msg = self.folders_msg();
        let main = &mut self.slots[MAIN];
        for pid in main.hosts() {
            main.send(pid, msg.clone());
        }
    }

    /// Every room learns the library changed.
    fn publish_library(&mut self, now: u64, infos: Vec<FileInfo>, tree: Vec<LibraryNode>) {
        let msg = encode_library(tree, sppy_proto::MAX_SERVER_MESSAGE_BYTES);
        // A folder that is not there has the library scanned again and again.
        let same = self.library_msg.as_ref().is_some_and(|sent| sent.text() == msg.text());
        for slot in &mut self.slots {
            let effects = slot.room.set_library(now, infos.clone());
            slot.apply(effects);
            if !same {
                slot.broadcast_encoded(&msg, None);
            }
        }
        self.library_msg = Some(msg);
    }

    /// The library as those who join get it.
    fn library_msg(&mut self) -> Encoded {
        let msg = self.library_msg.take().unwrap_or_else(|| {
            let tree = self.media.library.read().expect("library lock").tree();
            encode_library(tree, sppy_proto::MAX_SERVER_MESSAGE_BYTES)
        });
        self.library_msg.insert(msg).clone()
    }

    fn folders_msg(&self) -> ServerMsg {
        let folders = self
            .folders
            .roots
            .iter()
            .map(|r| MediaFolder {
                name: r.name.clone(),
                path: r.path.to_string_lossy().into_owned(),
                available: self.seen.get(&r.path).is_none_or(|s| s.there),
            })
            .collect();
        let adding = match &self.folders.adding {
            Adding::Anywhere => FolderAdding::Anywhere,
            Adding::Within(root) => {
                FolderAdding::Within { root: root.to_string_lossy().into_owned() }
            }
            Adding::NoMediaRoot => FolderAdding::NoMediaRoot,
        };
        ServerMsg::MediaFolders { folders, editable: self.folders.editable, adding }
    }

    /// Keep the `/media` token set equal to the sessions of all rooms.
    fn sync_sessions(&self) {
        let current = self.slots.iter().enumerate().flat_map(|(room, slot)| {
            slot.room.session_tokens().map(move |(token, pid)| (token, (room, pid)))
        });
        self.media.sessions.write().expect("sessions lock").replace(current);
    }

    fn rotate_invite(&mut self, seat: Seat, req_id: u32) {
        let slot = &mut self.slots[seat.room];
        match tokens::rotate_invite(&slot.dir) {
            Ok(t) => {
                *slot.tokens.invite.write().expect("invite lock") = t.invite.clone();
                for h in slot.hosts() {
                    slot.send(h, ServerMsg::InviteToken { token: t.invite.clone() });
                }
            }
            Err(e) => {
                tracing::error!("cannot rotate invite token: {e}");
                self.deny(seat, req_id, ErrorCode::InvalidRequest);
            }
        }
    }

    fn shutdown(&mut self) {
        let now = self.clock.now_ms();
        for (i, slot) in self.slots.iter_mut().enumerate() {
            // Nothing of a room removed since the last tick goes into the one added after it.
            slot.watch_files(i != MAIN);
            // The last try: its failure is told even if earlier ones were.
            slot.save_failed = false;
            slot.save(now, i != MAIN);
            for (_, (_, out)) in slot.conns.drain() {
                let _ =
                    out.try_send_msg(&ServerMsg::Closing { reason: CloseReason::ServerShutdown });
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

fn reject_message(code: &ErrorCode) -> String {
    match code {
        ErrorCode::BadToken => "invalid token".into(),
        ErrorCode::SessionExpired => "session expired".into(),
        ErrorCode::NicknameTaken => "nickname is already taken".into(),
        ErrorCode::RoomFull => "room is full".into(),
        ErrorCode::InvalidRequest => "invalid nickname".into(),
        ErrorCode::TooManyRequests => "too many connections, try again in a moment".into(),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sppy_proto::{RoomId, RoomSettings};

    fn room_config(name: &str) -> RoomConfig {
        RoomConfig {
            room_id: RoomId(name.into()),
            max_participants: 8,
            resume_grace_ms: 60_000,
            settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
            motd: None,
        }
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
        slot.watch_files(true);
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
        slot.watch_files(false);
        assert_eq!(slot.invite(), fresh.invite);
    }

    /// Held by each test in which a save fails. `tracing` asks only the thread that comes to a
    /// log line first whether anyone listens: another test would silence it for the one that
    /// reads the log.
    static FAILING_SAVES: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn failing_saves() -> std::sync::MutexGuard<'static, ()> {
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
        slot.watch_files(false);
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
        slot.watch_files(false);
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
        let mut slot = rx.recv_timeout(Duration::from_secs(10)).expect("the save is waited for");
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
            slot.watch_files(name != rooms::MAIN);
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

    /// The state is lost with the last save: that is told, also when the disk has been full
    /// for hours and the log said so back then.
    #[tokio::test]
    #[expect(clippy::disallowed_methods, reason = "no other test logs that line meanwhile")]
    async fn a_failed_last_save_is_told_again() {
        let _alone = failing_saves();
        #[derive(Clone, Default)]
        struct Log(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Log {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("state.json/x")).unwrap();
        let (mut hub, _rx) = test_hub(0);
        hub.slots[MAIN].dir = dir.path().to_path_buf();
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::ERROR)
            .with_writer(move || writer.clone())
            .finish();
        let errors = || {
            let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
            text.matches("cannot save the room").count()
        };
        tracing::subscriber::with_default(subscriber, || {
            hub.slots[MAIN].save(0, false);
            hub.slots[MAIN].save(1, false);
            assert_eq!(errors(), 1, "said once while it runs");
            hub.shutdown();
        });
        assert_eq!(errors(), 2);
    }

    #[tokio::test]
    async fn a_broadcast_is_encoded_once_for_everyone() {
        let config = RoomConfig {
            room_id: RoomId::main(),
            max_participants: 8,
            resume_grace_ms: 60_000,
            settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
            motd: None,
        };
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

    /// A hub with an empty main room and no shared folders; scans start `hash_delay_ms`
    /// after they are asked for. The receiver gets what the hub sends itself.
    fn test_hub(hash_delay_ms: u64) -> (Hub, mpsc::UnboundedReceiver<HubInput>) {
        let config = RoomConfig {
            room_id: RoomId::main(),
            max_participants: 8,
            resume_grace_ms: 60_000,
            settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
            motd: None,
        };
        let tokens = SharedTokens { host: "h".into(), invite: Arc::new(RwLock::new("i".into())) };
        let slot = RoomSlot::new(Room::new(config.clone()), PathBuf::new(), tokens);
        let folders = Folders {
            roots: Vec::new(),
            links: Default::default(),
            editable: false,
            adding: Adding::NoMediaRoot,
            config_file: None,
            hash_delay_ms,
            key: crate::library::LibraryKey::fixed(),
        };
        let (self_tx, self_rx) = mpsc::unbounded_channel();
        let back = self_tx.clone();
        let scanner = Scanner::new(move || {
            let _ = back.send(HubInput::FolderBack);
        });
        let hub = Hub::new(
            vec![slot],
            ServerClock::new(),
            PathBuf::new(),
            config,
            Arc::default(),
            folders,
            scanner,
            self_tx,
        );
        (hub, self_rx)
    }

    /// Hand the hub what it sends itself until a scan is among it.
    async fn scanned(hub: &mut Hub, rx: &mut mpsc::UnboundedReceiver<HubInput>) {
        loop {
            let next = tokio::time::timeout(Duration::from_secs(10), rx.recv());
            let input = next.await.expect("a scan in time").unwrap();
            let scan = matches!(input, HubInput::LibraryUpdated { .. });
            hub.handle(input);
            if scan {
                return;
            }
        }
    }

    /// Rescans asked for while one runs wait for it and come as one: scans at once would
    /// hash the same files again and write the fingerprint cache through the same
    /// temporary file.
    #[tokio::test]
    async fn rescans_asked_for_during_a_scan_run_after_it_as_one() {
        let (mut hub, mut rx) = test_hub(200);
        for _ in 0..3 {
            hub.spawn_scan();
        }
        let mut scans = 0;
        let quiet = std::time::Duration::from_secs(1);
        while let Ok(Some(input)) = tokio::time::timeout(quiet, rx.recv()).await {
            if matches!(input, HubInput::LibraryUpdated { .. }) {
                scans += 1;
            }
            hub.handle(input);
        }
        assert_eq!(scans, 2, "the first, then one for the two asked for meanwhile");
    }

    /// A hub whose host may add any folder; no scan starts during the test.
    fn hub_sharing(roots: &[(&str, &Path)]) -> (Hub, mpsc::UnboundedReceiver<HubInput>) {
        let (mut hub, rx) = test_hub(600_000);
        let root = |(name, path): &(&str, &Path)| MediaRoot {
            name: (*name).into(),
            path: path.to_path_buf(),
        };
        hub.folders.roots = roots.iter().map(root).collect();
        hub.folders.editable = true;
        hub.folders.adding = Adding::Anywhere;
        (hub, rx)
    }

    async fn seated(hub: &mut Hub, auth: Auth, conn_id: u64) -> (Seat, crate::outbound::Inbound) {
        let (out, sent) = crate::outbound::channel();
        let (reply, seat) = oneshot::channel();
        hub.handle(HubInput::Join { auth, nickname: format!("p{conn_id}"), conn_id, out, reply });
        (seat.await.unwrap().expect("joined"), sent)
    }

    fn add(hub: &mut Hub, seat: Seat, req_id: u32, path: &Path) {
        let path = path.to_string_lossy().into();
        let action = Action::AddMediaFolder { path, name: None };
        hub.handle(HubInput::Msg { seat, msg: ClientMsg::command(req_id, action) });
    }

    /// Hand the hub what it sends itself until `done`.
    async fn run_until(
        hub: &mut Hub,
        rx: &mut mpsc::UnboundedReceiver<HubInput>,
        done: impl Fn(&Hub) -> bool,
    ) {
        while !done(hub) {
            let next = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await;
            hub.handle(next.expect("an answer in time").unwrap());
        }
    }

    fn shown(hub: &Hub) -> Vec<(String, bool)> {
        let ServerMsg::MediaFolders { folders, .. } = hub.folders_msg() else { unreachable!() };
        folders.into_iter().map(|f| (f.name, f.available)).collect()
    }

    async fn denied(sent: &mut crate::outbound::Inbound) -> (u32, ErrorCode) {
        loop {
            let next = tokio::time::timeout(Duration::from_secs(10), sent.recv()).await;
            let msg = next.expect("told").unwrap();
            if let ServerMsg::Denied { req_id, code, .. } =
                sppy_proto::decode_server(msg.text().as_str()).unwrap()
            {
                return (req_id, code);
            }
        }
    }

    /// A network folder whose server is gone: the rooms go on, the host is told, and other
    /// folders can be added. It is there again as soon as it answers.
    #[tokio::test]
    async fn a_folder_that_does_not_answer_holds_up_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let [gone, good] = ["gone", "good"].map(|name| dir.path().join(name));
        std::fs::create_dir(&gone).unwrap();
        std::fs::create_dir(&good).unwrap();
        let (mut hub, mut rx) = hub_sharing(&[("Films", &gone)]);
        let (answer, answers) = std::sync::mpsc::channel::<()>();
        let answers = std::sync::Mutex::new(answers);
        hub.looks.short = Some((gone.clone(), Duration::from_millis(100)));
        let held = gone.clone();
        // Until `answer` is dropped.
        hub.looks.before = Some(Arc::new(move |path| {
            if path.starts_with(&held) {
                let _ = answers.lock().unwrap().recv();
            }
        }));
        let (seat, mut sent) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
        let shows = |films| move |hub: &Hub| shown(hub).contains(&("Films".into(), films));
        run_until(&mut hub, &mut rx, shows(false)).await;
        add(&mut hub, seat, 7, &gone.join("more"));
        let run = run_until(&mut hub, &mut rx, |_| false);
        let told = tokio::select! { told = denied(&mut sent) => told, () = run => unreachable!() };
        let problem = MediaFolderProblem::NotFound;
        assert_eq!(told, (7, ErrorCode::MediaFolder { problem }));
        add(&mut hub, seat, 8, &good);
        run_until(&mut hub, &mut rx, |hub| hub.folders.roots.len() == 2).await;
        assert_eq!(shown(&hub), [("Films".into(), false), ("good".into(), true)]);
        drop(answer);
        run_until(&mut hub, &mut rx, shows(true)).await;
    }

    /// It may only be slow, or back in a moment: what plays from it plays on.
    #[tokio::test]
    async fn the_files_of_a_folder_that_no_longer_answers_stay() {
        let dir = tempfile::tempdir().unwrap();
        let [gone, good] = ["gone", "good"].map(|name| dir.path().join(name));
        for path in [&gone, &good] {
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("film.mkv"), "x").unwrap();
        }
        let (mut hub, mut rx) = hub_sharing(&[("Gone", &gone), ("Good", &good)]);
        hub.folders.hash_delay_ms = 0;
        hub.data_dir = dir.path().join("data");
        hub.spawn_scan();
        scanned(&mut hub, &mut rx).await;
        std::fs::write(good.join("new.mkv"), "y").unwrap();
        let (answer, answers) = std::sync::mpsc::channel::<()>();
        let answers = std::sync::Mutex::new(answers);
        hub.scanner.looks.short = Some((gone.clone(), Duration::from_millis(100)));
        hub.scanner.looks.before = Some(Arc::new(move |path| {
            if path == gone {
                let _ = answers.lock().unwrap().recv();
            }
        }));
        hub.spawn_scan();
        scanned(&mut hub, &mut rx).await;
        let titles = |hub: &Hub| {
            let library = hub.media.library.read().unwrap();
            let mut titles: Vec<_> = library.files().map(|f| f.title.clone()).collect();
            titles.sort();
            titles
        };
        assert_eq!(titles(&hub), ["film", "film", "new"]);
        // It answers, and is scanned by itself.
        std::fs::write(dir.path().join("gone/more.mkv"), "z").unwrap();
        drop(answer);
        run_until(&mut hub, &mut rx, |hub| titles(hub).len() == 4).await;
    }

    /// However it went away, and though nobody saw it come back.
    #[tokio::test]
    async fn a_scan_that_missed_something_is_made_again() {
        let dir = tempfile::tempdir().unwrap();
        let [films, away] = ["films", "away"].map(|name| dir.path().join(name));
        std::fs::create_dir(&films).unwrap();
        std::fs::write(films.join("film.mkv"), "x").unwrap();
        let (mut hub, mut rx) = hub_sharing(&[("A", &films)]);
        hub.folders.hash_delay_ms = 0;
        hub.data_dir = dir.path().join("data");
        hub.rescan_pause = Duration::from_millis(50);
        let count = |hub: &Hub| hub.media.library.read().unwrap().files().count();
        for more in 1..3 {
            std::fs::rename(&films, &away).unwrap();
            hub.spawn_scan();
            // More than once: it is still away after the first pause.
            for _ in 0..3 {
                scanned(&mut hub, &mut rx).await;
            }
            std::fs::write(away.join(format!("{more}.mkv")), "x").unwrap();
            std::fs::rename(&away, &films).unwrap();
            run_until(&mut hub, &mut rx, |hub| count(hub) == 1 + more).await;
        }
        // Nothing is missed now: no more scans.
        run_until(&mut hub, &mut rx, |hub| !hub.scanning && !hub.rescan_waits).await;
        let quiet = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await;
        assert!(quiet.is_err(), "scanned for no reason");
    }

    /// The place where a drive is mounted is an empty folder while it is not. It may be
    /// mounted after the server has started, or be away for a while.
    #[tokio::test]
    async fn an_empty_folder_is_scanned_once_something_is_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let films = dir.path().join("films");
        std::fs::create_dir(&films).unwrap();
        let (mut hub, mut rx) = hub_sharing(&[("A", &films)]);
        hub.folders.hash_delay_ms = 0;
        hub.data_dir = dir.path().join("data");
        hub.rescan_pause = Duration::from_millis(50);
        let count = |hub: &Hub| hub.media.library.read().unwrap().files().count();
        hub.spawn_scan();
        for _ in 0..2 {
            scanned(&mut hub, &mut rx).await;
            assert_eq!(count(&hub), 0);
            let quiet = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await;
            assert!(quiet.is_err(), "scanned though it is still empty");
            std::fs::write(films.join("film.mkv"), "x").unwrap();
            run_until(&mut hub, &mut rx, |hub| count(hub) == 1 && !hub.filling).await;
            std::fs::remove_file(films.join("film.mkv")).unwrap();
            hub.spawn_scan();
        }
    }

    /// The first look may come in the middle of a copy: what is still being written, and
    /// what comes after it, is read as well.
    #[tokio::test]
    async fn a_folder_being_filled_is_scanned_until_it_stays_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let films = dir.path().join("films");
        std::fs::create_dir(&films).unwrap();
        let (mut hub, mut rx) = hub_sharing(&[("A", &films)]);
        hub.folders.hash_delay_ms = 0;
        hub.data_dir = dir.path().join("data");
        hub.rescan_pause = Duration::from_millis(50);
        let sizes = |hub: &Hub| {
            let library = hub.media.library.read().unwrap();
            let mut sizes: Vec<u64> = library.files().map(|f| f.size).collect();
            sizes.sort();
            sizes
        };
        hub.spawn_scan();
        scanned(&mut hub, &mut rx).await;
        std::fs::write(films.join("film.mkv"), "half").unwrap();
        run_until(&mut hub, &mut rx, |hub| sizes(hub) == [4]).await;
        std::fs::write(films.join("film.mkv"), "half and half").unwrap();
        std::fs::write(films.join("second.mkv"), "2").unwrap();
        run_until(&mut hub, &mut rx, |hub| sizes(hub) == [1, 13]).await;
        scanned(&mut hub, &mut rx).await;
        let quiet = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await;
        assert!(quiet.is_err(), "scanned though nothing changes any more");
    }

    #[test]
    fn the_pauses_before_rescans_grow_to_about_an_hour() {
        let minutes = [0, 1, 2, 6, 7, 1000].map(|n| rescan_pause(RESCAN_PAUSE, n).as_secs() / 60);
        assert_eq!(minutes, [1, 2, 4, 64, 64, 64]);
    }

    /// It may do so again and again: were the scan running then given up, none would ever
    /// bring anything.
    #[tokio::test]
    async fn a_folder_that_is_back_does_not_spoil_the_scan_running() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("film.mkv"), "x").unwrap();
        let (mut hub, mut rx) = hub_sharing(&[("A", dir.path())]);
        hub.folders.hash_delay_ms = 0;
        hub.data_dir = dir.path().join("data");
        hub.spawn_scan();
        hub.handle(HubInput::FolderBack);
        scanned(&mut hub, &mut rx).await;
        assert_eq!(hub.media.library.read().unwrap().files().count(), 1);
        assert!(hub.scanning, "and one more comes");
    }

    /// A drive that gave errors for a while is seen again when a host joins.
    #[tokio::test]
    async fn a_folder_that_is_there_again_is_scanned() {
        let dir = tempfile::tempdir().unwrap();
        let films = dir.path().join("films");
        let (mut hub, mut rx) = hub_sharing(&[("A", &films)]);
        hub.folders.hash_delay_ms = 0;
        hub.data_dir = dir.path().join("data");
        hub.look_at_folders();
        run_until(&mut hub, &mut rx, |hub| hub.looking.is_empty()).await;
        assert!(!hub.scanning);
        std::fs::create_dir(&films).unwrap();
        std::fs::write(films.join("film.mkv"), "x").unwrap();
        hub.look_at_folders();
        scanned(&mut hub, &mut rx).await;
        assert_eq!(hub.media.library.read().unwrap().files().count(), 1);
    }

    /// The host's connection may break while the folder is looked at.
    #[tokio::test]
    async fn a_folder_is_added_although_its_host_reconnected_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, mut rx) = hub_sharing(&[]);
        let (seat, _sent) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
        add(&mut hub, seat, 7, dir.path());
        let session_token = hub.slots[MAIN].room.session_tokens().next().unwrap().0.to_owned();
        hub.handle(HubInput::Disconnected { seat });
        let (again, _sent) = seated(&mut hub, Auth::Resume { session_token }, 2).await;
        assert_eq!(again.pid, seat.pid);
        run_until(&mut hub, &mut rx, |hub| !hub.folders.roots.is_empty()).await;
    }

    /// The folder is looked at before it is added: what is asked meanwhile waits for that.
    #[tokio::test]
    async fn folder_changes_are_made_in_the_order_asked() {
        let dir = tempfile::tempdir().unwrap();
        let [a, b] = ["a", "b"].map(|name| dir.path().join(name));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let (mut hub, mut rx) = hub_sharing(&[]);
        let (seat, _sent) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
        add(&mut hub, seat, 1, &a);
        let action = Action::RemoveMediaFolder { name: "a".into() };
        hub.handle(HubInput::Msg { seat, msg: ClientMsg::command(2, action) });
        add(&mut hub, seat, 3, &b);
        run_until(&mut hub, &mut rx, |hub| shown(hub).iter().any(|(name, _)| name == "b")).await;
        assert_eq!(shown(&hub), [("b".into(), true)]);
    }

    /// Nothing forbids it in a config file written by hand.
    #[tokio::test]
    async fn a_folder_shared_under_two_names_is_there_under_both() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, mut rx) = hub_sharing(&[("A", dir.path()), ("B", dir.path())]);
        hub.look_at_folders();
        run_until(&mut hub, &mut rx, |hub| hub.looking.is_empty()).await;
        assert_eq!(shown(&hub), [("A".into(), true), ("B".into(), true)]);
        assert!(hub.seen.contains_key(dir.path()));
    }

    /// A folder already shared through a link is known by where the last look found it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_folder_shared_through_a_link_is_not_added_again() {
        let dir = tempfile::tempdir().unwrap();
        let (films, link) = (dir.path().join("films"), dir.path().join("link"));
        std::fs::create_dir(&films).unwrap();
        std::os::unix::fs::symlink(&films, &link).unwrap();
        let (mut hub, mut rx) = hub_sharing(&[("Link", &link)]);
        let (seat, mut sent) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
        run_until(&mut hub, &mut rx, |hub| hub.looking.is_empty()).await;
        add(&mut hub, seat, 7, &films);
        let run = run_until(&mut hub, &mut rx, |_| false);
        let told = tokio::select! { told = denied(&mut sent) => told, () = run => unreachable!() };
        let problem = MediaFolderProblem::AlreadyShared;
        assert_eq!(told, (7, ErrorCode::MediaFolder { problem }));
    }

    /// A player may ask for the media the moment its client has the Welcome: the token in it
    /// is good by then, not only after the library is on its way too.
    #[test]
    fn the_token_of_a_join_is_good_before_the_join_is_told() {
        let (mut hub, _rx) = test_hub(0);
        let media = hub.media.clone();
        let (out, mut sent) = crate::outbound::channel();
        let (reply, _seat) = oneshot::channel();
        // Held, it stops the join where the library is read, with the Welcome already sent.
        let library = media.library.write().unwrap();
        let joining = std::thread::spawn(move || {
            let auth = Auth::Invite { token: "i".into() };
            hub.handle(HubInput::Join { auth, nickname: "a".into(), conn_id: 1, out, reply });
        });
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let welcome = runtime.block_on(sent.recv()).unwrap();
        let ServerMsg::Welcome(w) = sppy_proto::decode_server(welcome.text().as_str()).unwrap()
        else {
            panic!("{}", welcome.text())
        };
        let known = media.sessions.read().unwrap().get(&w.session_token).is_some();
        drop(library);
        joining.join().unwrap();
        assert!(known);
    }

    /// A folder no longer shared is not served from the moment it goes, not only once the
    /// scan of what is left (minutes, with a big library) is done.
    #[tokio::test]
    async fn the_files_of_a_folder_no_longer_shared_go_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join(format!("{name}.mkv")), name).unwrap();
            MediaRoot { name: name.into(), path }
        };
        let (a, b) = (root("a"), root("b"));
        let (mut hub, mut rx) = test_hub(0);
        hub.data_dir = dir.path().join("data");
        hub.set_folders(vec![a.clone(), b]);
        scanned(&mut hub, &mut rx).await;
        let key = hub.folders.key.clone();
        let id = |name: &str| {
            let (root, rel) = (dir.path().join(name), format!("{name}.mkv"));
            crate::library::file_id(&key, &root, std::path::Path::new(&rel)).0
        };
        assert!(hub.media.resolve(&id("b"), None, false).is_some());

        hub.folders.hash_delay_ms = 60_000;
        hub.set_folders(vec![a]);
        assert!(hub.media.resolve(&id("b"), None, false).is_none(), "still served");
        assert!(hub.media.resolve(&id("a"), None, false).is_some());
    }

    /// A folder renamed (the same path, another name) keeps its files: the playlists and
    /// the guests' copies know them by their ids.
    #[tokio::test]
    async fn the_files_of_a_renamed_folder_keep_their_ids() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("media");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("x.mkv"), "x").unwrap();
        let (mut hub, mut rx) = test_hub(0);
        hub.data_dir = dir.path().join("data");
        hub.set_folders(vec![MediaRoot { name: "Old".into(), path: path.clone() }]);
        scanned(&mut hub, &mut rx).await;
        let id = hub.media.library.read().unwrap().files().next().unwrap().file_id.0.clone();

        hub.set_folders(vec![MediaRoot { name: "New".into(), path }]);
        assert!(hub.media.resolve(&id, None, false).is_some(), "gone until the rescan");
        let tree = hub.media.library.read().unwrap().tree();
        assert!(matches!(&tree[..], [LibraryNode::Dir { name, .. }] if name == "New"));
        scanned(&mut hub, &mut rx).await;
        assert!(hub.media.resolve(&id, None, false).is_some(), "another id after the rescan");
    }

    /// What a connection left behind when its participant came back on another one (its
    /// last messages may reach the hub after that) is not taken as theirs.
    #[tokio::test]
    async fn a_replaced_connection_no_longer_speaks_for_its_participant() {
        let (mut hub, _self_rx) = test_hub(0);
        let mut enter = |auth: Auth, conn_id: u64| {
            let (out, rx) = crate::outbound::channel();
            let (reply, seat) = oneshot::channel();
            let nickname = "a".to_owned();
            hub.handle(HubInput::Join { auth, nickname, conn_id, out, reply });
            (seat, rx)
        };
        let (old, mut old_rx) = enter(Auth::Invite { token: "i".into() }, 1);
        let old = old.await.unwrap().unwrap();
        let session_token = loop {
            let sent = old_rx.recv().await.unwrap();
            if let Ok(ServerMsg::Welcome(w)) = sppy_proto::decode_server(sent.text().as_str()) {
                break w.session_token;
            }
        };
        let (new, mut new_rx) = enter(Auth::Resume { session_token }, 2);
        assert_eq!(new.await.unwrap().unwrap().pid, old.pid);
        // Whatever is waiting for it now.
        async fn waiting(rx: &mut crate::outbound::Inbound) -> Vec<ServerMsg> {
            let mut out = Vec::new();
            let soon = std::time::Duration::from_millis(10);
            while let Ok(Some(sent)) = tokio::time::timeout(soon, rx.recv()).await {
                out.push(sppy_proto::decode_server(sent.text().as_str()).unwrap());
            }
            out
        }
        waiting(&mut new_rx).await;

        hub.handle(HubInput::Msg { seat: old, msg: ClientMsg::Chat { text: "stale".into() } });
        hub.handle(HubInput::Bye { seat: old });
        hub.handle(HubInput::ProtocolError { seat: old });

        let chat = waiting(&mut new_rx).await;
        assert!(
            !chat.iter().any(|m| matches!(m, ServerMsg::Event(sppy_proto::Event::Chat(_)))),
            "{chat:?}"
        );
        let me = hub.slots[MAIN].room.state().participants.into_iter().find(|p| p.id == old.pid);
        assert!(me.is_some_and(|p| p.connected), "still in, on the new connection");
        assert!(hub.slots[MAIN].conns.contains_key(&old.pid));
    }

    /// The library may take megabytes: it is made once for everyone, those who join later
    /// included, and sent again only when it has changed.
    #[tokio::test]
    async fn the_library_is_made_once_and_sent_when_it_changes() {
        use futures_util::FutureExt;
        let (mut hub, _self_rx) = test_hub(0);
        let library = |sent: &mut crate::outbound::Inbound| {
            let mut found = Vec::new();
            while let Some(Some(msg)) = sent.recv().now_or_never() {
                let text = msg.text().clone();
                if matches!(sppy_proto::decode_server(text.as_str()), Ok(ServerMsg::Library { .. }))
                {
                    found.push(text);
                }
            }
            found
        };
        let dir = |name: &str| vec![LibraryNode::Dir { name: name.into(), children: vec![] }];
        hub.publish_library(0, vec![], dir("Films"));
        let (_, mut a) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
        let (_, mut b) = seated(&mut hub, Auth::Invite { token: "i".into() }, 2).await;
        let (to_a, to_b) = (library(&mut a), library(&mut b));
        assert!(to_a.len() == 1 && to_a[0].contains("Films"), "{to_a:?}");
        assert_eq!(to_a[0].as_str().as_ptr(), to_b[0].as_str().as_ptr(), "one buffer");
        hub.publish_library(1, vec![], dir("Films"));
        assert!(library(&mut a).is_empty(), "nothing new");
        hub.publish_library(2, vec![], dir("Series"));
        assert!(library(&mut a)[0].contains("Series") && library(&mut b)[0].contains("Series"));
    }

    #[test]
    fn a_library_no_client_would_take_is_not_sent() {
        let roots = vec![LibraryNode::Dir { name: "x".repeat(1000), children: vec![] }];
        let size = |max| encode_library(roots.clone(), max).text().len();
        assert!(size(2000) > 1000);
        assert!(size(1000) < 100, "an empty one instead");
    }

    /// A participant whose messages pile up unread is let go: the room counts it as
    /// disconnected (it may resume), and its queue no longer grows.
    #[test]
    fn a_full_queue_disconnects_its_participant() {
        let config = RoomConfig {
            room_id: RoomId::main(),
            max_participants: 8,
            resume_grace_ms: 60_000,
            settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
            motd: None,
        };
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

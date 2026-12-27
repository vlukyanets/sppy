//! The room actor: one task owns the server's rooms and every participant's outbound
//! channel. The rooms share the library; the main room's host is the server's admin.

use sppy_common::config::MediaRoot;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use sppy_common::folders;
use sppy_proto::{
    Action, Auth, ClientMsg, CloseReason, ErrorCode, FolderAdding, LibraryNode, MediaFolder,
    MediaFolderProblem, ParticipantId, ServerMsg,
};
use tokio::sync::{mpsc, oneshot};

use crate::clock::ServerClock;
use crate::library::Library;
use crate::media::{SharedMedia, scan_with_fingerprints};
use crate::room::{Effect, FileInfo, JoinRequest, JoinRole, Joined, Room, RoomConfig};
use crate::{rooms, tokens};

const TICK: Duration = Duration::from_millis(250);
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
        library: Option<Library>,
    },
    /// The embedding app replaced the shared folders.
    SetMediaFolders(Vec<MediaRoot>),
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
    tokens_stamp: Option<(std::time::SystemTime, u64)>,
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
        if let Some((_, out)) = self.conns.get(&to)
            && out.try_send_msg(&msg).is_err()
        {
            self.overflowed.push(to);
        }
    }

    /// To everyone in the room but `except`.
    fn broadcast(&mut self, msg: &ServerMsg, except: Option<ParticipantId>) {
        // Encoded once: everyone's copy shares the buffer.
        let encoded = Encoded::new(msg);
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
        let since = self.last_save_ms.map(|t| now.saturating_sub(t));
        let due = match since {
            None => self.dirty,
            Some(since) => {
                (self.dirty && since >= SAVE_MIN_INTERVAL_MS)
                    || (self.room.playback().is_playing() && since >= SAVE_PLAYING_INTERVAL_MS)
            }
        };
        if due {
            self.save(now);
        }
    }

    fn save(&mut self, now: u64) {
        if self.closed {
            return;
        }
        self.last_save_ms = Some(now);
        match crate::persist::save_state(&self.dir, &self.room.persisted(now)) {
            Ok(()) => {
                self.dirty = false;
                self.save_failed = false;
            }
            // Said once, not at every try until the disk has room again.
            Err(e) if !std::mem::replace(&mut self.save_failed, true) => {
                tracing::error!("cannot save the room in {}: {e}", self.dir.display());
            }
            Err(e) => tracing::debug!("still cannot save the room: {e}"),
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
    folders: Folders,
    scan_generation: u64,
    /// A scan runs. Another one waits for it: at once they would hash the same files again
    /// and write the fingerprint cache through the same temporary file.
    scanning: bool,
    /// A scan was asked for while one ran: it starts when that one ends.
    scan_wanted: bool,
    self_tx: mpsc::UnboundedSender<HubInput>,
    /// When the rooms folder was last looked at for new rooms.
    rooms_looked_up: Option<u64>,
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
        self_tx: mpsc::UnboundedSender<HubInput>,
    ) -> Hub {
        assert!(!slots.is_empty(), "the main room is always there");
        Hub {
            slots,
            clock,
            data_dir,
            room_config,
            media,
            folders,
            scan_generation: 0,
            scanning: false,
            scan_wanted: false,
            self_tx,
            rooms_looked_up: None,
        }
    }

    /// Hash fingerprints / rescan in the background; the result comes back as `LibraryUpdated`.
    /// While a scan runs, its result is now out of date, and one more starts after it,
    /// however many were asked for meanwhile.
    pub fn spawn_scan(&mut self) {
        self.scan_generation += 1;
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
        let tx = self.self_tx.clone();
        let delay = Duration::from_millis(self.folders.hash_delay_ms);
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let scan = tokio::task::spawn_blocking(move || {
                scan_with_fingerprints(&key, &roots, links, &data_dir)
            });
            let library =
                scan.await.inspect_err(|e| tracing::error!("library scan failed: {e}")).ok();
            let _ = tx.send(HubInput::LibraryUpdated { generation, library });
        });
    }

    pub async fn run(mut self, mut rx: mpsc::UnboundedReceiver<HubInput>) {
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
                            }
                        }
                        // The server sends all state first: nobody asks for it.
                        let roots = self.media.library.read().expect("library lock").tree();
                        self.slots[room].send(participant_id, ServerMsg::Library { roots });
                    }
                    Err(code) => {
                        let message = reject_message(&code);
                        let _ = reply.send(Err(ServerMsg::Reject { code, message }));
                    }
                }
            }
            HubInput::Msg { seat, msg } => {
                let Some(slot) = self.slots.get_mut(seat.room) else { return };
                if !slot.holds(seat) {
                    return;
                }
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
                        let result = self.check_change(seat).and_then(|()| {
                            let path = std::path::Path::new(&path);
                            match &self.folders.adding {
                                Adding::Anywhere => {}
                                Adding::Within(root) => folders::check_within(path, root)?,
                                Adding::NoMediaRoot => Err(MediaFolderProblem::NoMediaRoot)?,
                            }
                            let root =
                                folders::new_folder(&self.folders.roots, path, name.as_deref())?;
                            let mut roots = self.folders.roots.clone();
                            roots.push(root);
                            Ok(roots)
                        });
                        self.change_folders(seat, req_id, result);
                    }
                    Action::RemoveMediaFolder { name } => {
                        let result = self.check_change(seat).and_then(|()| {
                            let mut roots = self.folders.roots.clone();
                            let before = roots.len();
                            roots.retain(|r| r.name != name);
                            if roots.len() == before {
                                return Err(ErrorCode::MediaFolder {
                                    problem: MediaFolderProblem::UnknownFolder,
                                });
                            }
                            Ok(roots)
                        });
                        self.change_folders(seat, req_id, result);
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
                let Some(slot) = self.slots.get_mut(seat.room) else { return };
                if !slot.holds(seat) {
                    return;
                }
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
                let Some(slot) = self.slots.get_mut(seat.room) else { return };
                if slot.holds(seat) {
                    slot.room.confirm_session(seat.pid);
                }
            }
            HubInput::Disconnected { seat } => {
                let Some(slot) = self.slots.get_mut(seat.room) else { return };
                if slot.holds(seat) {
                    slot.conns.remove(&seat.pid);
                    let effects = slot.room.disconnected(now, seat.pid);
                    slot.apply(effects);
                }
            }
            HubInput::Bye { seat } => {
                let Some(slot) = self.slots.get_mut(seat.room) else { return };
                if !slot.holds(seat) {
                    return;
                }
                slot.conns.remove(&seat.pid);
                let effects = slot.room.leave(now, seat.pid);
                slot.apply(effects);
            }
            HubInput::SetMediaFolders(roots) => self.set_folders(roots),
            HubInput::LibraryUpdated { generation, library } => {
                self.scanning = false;
                if std::mem::take(&mut self.scan_wanted) {
                    self.start_scan();
                }
                let Some(lib) = library.filter(|_| generation == self.scan_generation) else {
                    return;
                };
                let (infos, tree) = (lib.file_infos(), lib.tree());
                *self.media.library.write().expect("library lock") = lib;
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
            Some(file) => folders::save_media_to_file(file, &roots).map(|()| roots).map_err(|e| {
                tracing::error!("cannot save {}: {e}", file.display());
                ErrorCode::MediaFolder { problem: MediaFolderProblem::CannotSave }
            }),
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
        if let Some((infos, tree)) = left {
            self.publish_library(self.clock.now_ms(), infos, tree);
        }
        let msg = self.folders_msg();
        let main = &mut self.slots[MAIN];
        for pid in main.hosts() {
            main.send(pid, msg.clone());
        }
    }

    /// Every room learns the library changed.
    fn publish_library(&mut self, now: u64, infos: Vec<FileInfo>, tree: Vec<LibraryNode>) {
        for slot in &mut self.slots {
            let effects = slot.room.set_library(now, infos.clone());
            slot.apply(effects);
            let msg = ServerMsg::Library { roots: tree.clone() };
            slot.apply(vec![Effect::Broadcast { msg }]);
        }
    }

    fn folders_msg(&self) -> ServerMsg {
        let folders = self
            .folders
            .roots
            .iter()
            .map(|r| MediaFolder {
                name: r.name.clone(),
                path: r.path.to_string_lossy().into_owned(),
                available: r.path.is_dir(),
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
            slot.save(now);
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

    /// A full disk stays full for a while: tried again as often as other saves, not four
    /// times a second, each time with a line in the log.
    #[test]
    fn a_save_that_failed_is_tried_again_later() {
        let dir = tempfile::tempdir().unwrap();
        let mut slot = open_room(dir.path(), room_config(rooms::MAIN)).unwrap();
        // A folder in the way: nothing can be renamed over it.
        let state = dir.path().join("state.json");
        std::fs::create_dir_all(state.join("x")).unwrap();
        slot.dirty = true;
        slot.maybe_save(1_000);
        std::fs::remove_dir_all(&state).unwrap();
        slot.maybe_save(1_250);
        assert!(!state.exists(), "tried again at the next tick");
        slot.maybe_save(1_000 + SAVE_MIN_INTERVAL_MS);
        assert!(state.is_file());
    }

    /// The state is lost with the last save: that is told, also when the disk has been full
    /// for hours and the log said so back then.
    #[tokio::test]
    async fn a_failed_last_save_is_told_again() {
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
            hub.slots[MAIN].save(0);
            hub.slots[MAIN].save(1);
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
        let hub = Hub::new(
            vec![slot],
            ServerClock::new(),
            PathBuf::new(),
            config,
            Arc::default(),
            folders,
            self_tx,
        );
        (hub, self_rx)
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
        let scanned = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv());
        hub.handle(scanned.await.unwrap().unwrap());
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
        let scanned = async |hub: &mut Hub, rx: &mut mpsc::UnboundedReceiver<HubInput>| {
            let next = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv());
            hub.handle(next.await.unwrap().unwrap());
        };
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

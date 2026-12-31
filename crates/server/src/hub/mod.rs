//! The room actor: one task owns the server's rooms and every participant's outbound
//! channel. The rooms share the library; the main room's host is the server's admin.

pub mod folders;
mod slot;
pub mod work;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sppy_proto::{
    Action, Auth, ClientMsg, CloseReason, ErrorCode, LibraryNode, ParticipantId, ReqId, ServerMsg,
};
use tokio::sync::{mpsc, oneshot};

use self::folders::{Asker, Change, Event, Found, NewFolder, SharedFolders};
use self::work::Work;
use crate::clock::ServerClock;
use crate::listing::Listing;
use crate::media::SharedMedia;
use crate::room::{FileInfo, JoinRequest, JoinRole, Joined, RoomConfig};
use crate::scanner::Scanned;
use crate::{rooms, tokens};

const TICK: Duration = Duration::from_millis(250);
/// Rooms added while the server runs are looked for at most this often: every wrong
/// token would make the server read the rooms folder.
const ROOMS_LOOKUP_MS: u64 = 1_000;
/// The longest a join waits for that look.
const ROOMS_LOOKUP_WAIT_MS: u64 = 5_000;

pub use crate::outbound::Outbound;
pub use slot::{Files, RoomSlot, open_room};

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
    /// The new invite link this participant asked for is saved (see [`RoomSlot::link_made`]).
    LinkMade {
        seat: Seat,
        req_id: ReqId,
        made: Result<bool, crate::ServerError>,
        files: Option<Files>,
    },
    /// The rooms folder was looked at: the rooms added since.
    RoomsFound {
        rooms: Vec<RoomSlot>,
    },
    /// Something about the shared folders.
    Folders(folders::Event),
}

pub struct Hub {
    /// The main room first.
    slots: Vec<RoomSlot>,
    clock: ServerClock,
    /// The other rooms live here.
    data_dir: PathBuf,
    /// For rooms added while the server runs (`sppy-server room add`).
    room_config: RoomConfig,
    media: Arc<SharedMedia>,
    folders: SharedFolders,
    work: Work,
    self_tx: mpsc::UnboundedSender<HubInput>,
    /// When the last look for new rooms in the rooms folder ended.
    rooms_looked_up: Option<u64>,
    /// Since when the rooms folder is being looked at.
    looking_for_rooms: Option<u64>,
    /// Joins with a token no room knows, until that look ends.
    joins_waiting: Vec<HubInput>,
}

impl Hub {
    pub fn new(
        slots: Vec<RoomSlot>,
        clock: ServerClock,
        data_dir: PathBuf,
        room_config: RoomConfig,
        media: Arc<SharedMedia>,
        folders: SharedFolders,
        work: Work,
    ) -> Hub {
        let self_tx = work.hub.clone();
        assert!(!slots.is_empty(), "the main room is always there");
        Hub {
            slots,
            clock,
            data_dir,
            room_config,
            media,
            folders,
            work,
            self_tx,
            rooms_looked_up: None,
            looking_for_rooms: None,
            joins_waiting: Vec::new(),
        }
    }

    pub async fn run(mut self, mut rx: mpsc::UnboundedReceiver<HubInput>) {
        self.on_folders(Event::Rescan);
        self.on_folders(Event::Look);
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                input = rx.recv() => match input {
                    Some(HubInput::Shutdown { done }) => {
                        self.shutdown();
                        // Last: its disk may be another one, which does not answer.
                        self.save_last_changes(&mut rx).await;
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
                    self.refuse_late_joins(now);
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

    /// Save the folder changes that wait for the one being saved: they were asked for before
    /// the server was stopped.
    async fn save_last_changes(&mut self, rx: &mut mpsc::UnboundedReceiver<HubInput>) {
        while self.work.finish().await {
            while let Ok(input) = rx.try_recv() {
                let HubInput::Folders(saved @ Event::Saved { .. }) = input else { continue };
                for effect in self.folders.handle(saved) {
                    if let folders::Effect::Save(save) = effect {
                        self.work.save(save);
                    }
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
                if self.may_be_for_a_new_room(now, &auth) {
                    let join = HubInput::Join { auth, nickname, conn_id, out, reply };
                    self.joins_waiting.push(join);
                    return;
                }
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
                                let msg = self.folders.message();
                                self.slots[MAIN].send(participant_id, msg);
                                self.on_folders(Event::Look);
                            }
                        }
                        // The server sends all state first: nobody asks for it.
                        let version = self.library_version();
                        self.slots[room].send(participant_id, ServerMsg::Library { version });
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
                    Action::RotateInvite => {
                        slot.links_wanted.push_back((seat, req_id));
                        let hub = self.self_tx.clone();
                        self.slots[seat.room].make_link(&hub);
                    }
                    _ if !is_admin(&self.slots, seat) => {
                        self.deny(seat, req_id, ErrorCode::NotHost);
                    }
                    Action::AddMediaFolder { path, name } => {
                        let change = Change::Add(NewFolder { path: path.into(), name });
                        self.on_folders(Event::Asked { asker: Asker { seat, req_id }, change });
                    }
                    Action::RemoveMediaFolder { name } => {
                        let change = Change::Remove { name };
                        self.on_folders(Event::Asked { asker: Asker { seat, req_id }, change });
                    }
                    Action::RescanLibrary => self.on_folders(Event::Rescan),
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
            HubInput::LinkMade { seat, req_id, made, files } => {
                let slot = &mut self.slots[seat.room];
                if let Err(e) = slot.link_made(seat, req_id, made, files, seat.room != MAIN) {
                    tracing::error!("cannot rotate invite token: {e}");
                    self.deny(seat, req_id, ErrorCode::InvalidRequest);
                }
                self.slots[seat.room].make_link(&self.self_tx);
            }
            HubInput::RoomsFound { rooms } => {
                self.rooms_looked_up = Some(now);
                self.looking_for_rooms = None;
                self.open_rooms(rooms);
                for join in std::mem::take(&mut self.joins_waiting) {
                    self.handle(join);
                }
            }
            HubInput::Folders(event) => self.on_folders(event),
            HubInput::LibraryUpdated { generation, scanned } => {
                self.library_scanned(now, generation, scanned);
            }
            HubInput::Shutdown { .. } => unreachable!("handled in run"),
        }
    }

    /// The join to the room `auth` is for.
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
        let (i, role) = self.place(&auth).ok_or(ErrorCode::BadToken)?;
        let request = JoinRequest { nickname, role, session_token: tokens::generate_token() };
        self.slots[i].room.join(now, request).map(|joined| (i, joined))
    }

    /// The room whose link carries the token of `auth`, and as what it lets in.
    fn place(&self, auth: &Auth) -> Option<(usize, JoinRole)> {
        let mut open = self.slots.iter().enumerate().filter(|(_, s)| !s.closed);
        open.find_map(|(i, slot)| match auth {
            // A link carries one token: the host token in it makes you the host.
            Auth::Host { token } | Auth::Invite { token }
                if tokens::token_eq(token, &slot.tokens.host) =>
            {
                Some((i, JoinRole::Host))
            }
            Auth::Invite { token } if slot.invites(token) => Some((i, JoinRole::Guest)),
            _ => None,
        })
    }

    /// Whether a join has to wait: a token no room knows may belong to a room added since the
    /// start, and the rooms folder is being looked at for one.
    fn may_be_for_a_new_room(&mut self, now: u64, auth: &Auth) -> bool {
        if matches!(auth, Auth::Resume { .. }) || self.place(auth).is_some() {
            return false;
        }
        if let Some(since) = self.looking_for_rooms {
            return now.saturating_sub(since) < ROOMS_LOOKUP_WAIT_MS;
        }
        if self.rooms_looked_up.is_some_and(|t| now.saturating_sub(t) < ROOMS_LOOKUP_MS) {
            return false;
        }
        self.look_for_rooms(now)
    }

    /// Look for rooms added (`sppy-server room add`) since the last time, on a thread of its
    /// own: the disk may not answer. `RoomsFound` tells what came of it.
    fn look_for_rooms(&mut self, now: u64) -> bool {
        let open = self.slots.iter().filter(|s| !s.closed);
        let open: Vec<_> = open.map(|s| s.room.state().room_id.clone()).collect();
        let (data_dir, config) = (self.data_dir.clone(), self.room_config.clone());
        let hub = self.self_tx.clone();
        let started = std::thread::Builder::new().name("rooms".into()).spawn(move || {
            let mut found = Vec::new();
            for name in rooms::list(&data_dir) {
                let room_id = sppy_proto::RoomId(name.clone());
                if open.contains(&room_id) {
                    continue;
                }
                let dir = rooms::room_dir(&data_dir, &name);
                match open_room(&dir, RoomConfig { room_id, ..config.clone() }) {
                    Ok(slot) => found.push(slot),
                    Err(e) => tracing::warn!("cannot open room {name}: {e}"),
                }
            }
            let _ = hub.send(HubInput::RoomsFound { rooms: found });
        });
        match started {
            Ok(_) => self.looking_for_rooms = Some(now),
            Err(e) => tracing::warn!("cannot look for new rooms: {e}"),
        }
        self.looking_for_rooms.is_some()
    }

    fn open_rooms(&mut self, rooms: Vec<RoomSlot>) {
        for mut slot in rooms {
            let id = slot.room.state().room_id.clone();
            // The others got it with the last scan; nobody is here to be told.
            let files = self.media.library.read().expect("library lock").file_infos();
            let _ = slot.room.set_library(self.clock.now_ms(), files);
            tracing::info!("room {} opened", id.0);
            // A room removed and added again takes the place of the old one.
            match self.slots.iter().position(|s| s.room.state().room_id == id) {
                Some(i) => self.slots[i] = slot,
                None => self.slots.push(slot),
            }
        }
    }

    /// The disk with the rooms does not answer: nobody waits for it longer than this.
    fn refuse_late_joins(&mut self, now: u64) {
        let late = |since| now.saturating_sub(since) >= ROOMS_LOOKUP_WAIT_MS;
        if self.looking_for_rooms.is_some_and(late) {
            for join in std::mem::take(&mut self.joins_waiting) {
                if let HubInput::Join { reply, .. } = join {
                    let code = ErrorCode::BadToken;
                    let _ =
                        reply.send(Err(ServerMsg::Reject { message: reject_message(&code), code }));
                }
            }
        }
    }

    /// The room `seat` is in, unless its connection is no longer its participant's.
    fn seated(&mut self, seat: Seat) -> Option<&mut RoomSlot> {
        self.slots.get_mut(seat.room).filter(|slot| slot.holds(seat))
    }

    fn deny(&mut self, seat: Seat, req_id: sppy_proto::ReqId, code: ErrorCode) {
        let slot = &mut self.slots[seat.room];
        let effects = slot.room.denied(seat.pid, req_id, code);
        slot.apply(effects);
    }

    /// Tell the shared folders what happened, and do what they need done for it.
    fn on_folders(&mut self, event: Event) {
        for effect in self.folders.handle(event) {
            match effect {
                folders::Effect::Look(path) => self.work.look(path),
                folders::Effect::Check(check) => self.work.check(check),
                folders::Effect::Save(save) => self.work.save(save),
                folders::Effect::Deny { asker, code } => self.deny(asker.seat, asker.req_id, code),
                folders::Effect::Tell => {
                    let msg = self.folders.message();
                    let main = &mut self.slots[MAIN];
                    for pid in main.hosts() {
                        main.send(pid, msg.clone());
                    }
                }
                folders::Effect::KeepShared => self.keep_shared(),
                folders::Effect::Scan { generation, roots } => self.work.scan(generation, roots),
                folders::Effect::RescanAfter(pause) => self.work.rescan_after(pause),
                folders::Effect::WatchEmpty { folders, every } => {
                    self.work.watch_empty(folders, every);
                }
                folders::Effect::FilledAfter(pause) => self.work.filled_after(pause),
            }
        }
    }

    /// The library without the files of folders no longer shared.
    fn keep_shared(&mut self) {
        let roots = self.folders.roots();
        tracing::info!("shared folders: {:?}", roots.iter().map(|r| &r.name).collect::<Vec<_>>());
        let left = {
            let mut lib = self.media.library.write().expect("library lock");
            lib.keep_roots(roots).then(|| (lib.file_infos(), lib.tree()))
        };
        if let Some((infos, tree)) = left {
            self.publish_library(self.clock.now_ms(), infos, tree);
        }
    }

    /// A scan ended: what it found is the library, unless the folders have changed since.
    fn library_scanned(&mut self, now: u64, generation: u64, scanned: Option<Scanned>) {
        let scanned = scanned.filter(|_| self.folders.expects(generation));
        let Some(Scanned { library: mut lib, silent, empty, complete }) = scanned else {
            self.on_folders(Event::Scanned(None));
            return;
        };
        let mut library = self.media.library.write().expect("library lock");
        lib.keep_files(&silent, &library);
        let (infos, tree) = (lib.file_infos(), lib.tree());
        let files = |lib: &crate::library::Library| -> HashMap<PathBuf, _> {
            lib.files().map(|f| (f.abs_path.clone(), (f.size, f.mtime))).collect()
        };
        let changed = files(&lib) != files(&library);
        *library = lib;
        drop(library);
        self.on_folders(Event::Scanned(Some(Found { missed: !complete, empty, changed })));
        self.publish_library(now, infos, tree);
    }

    /// Every room learns the library changed.
    fn publish_library(&mut self, now: u64, infos: Vec<FileInfo>, tree: Vec<LibraryNode>) {
        let before = self.media.listing().map(|l| l.version.clone());
        let version = self.list(tree);
        for slot in &mut self.slots {
            let effects = slot.room.set_library(now, infos.clone());
            slot.apply(effects);
            // A folder that is not there has the library scanned again and again.
            if before.as_ref() != Some(&version) {
                slot.broadcast(&ServerMsg::Library { version: version.clone() }, None);
            }
        }
    }

    /// Have the clients get `tree` as the library: its version.
    fn list(&self, tree: Vec<LibraryNode>) -> String {
        let listing = Listing::new(tree);
        let version = listing.version.clone();
        let mut current = self.media.listing.write().expect("listing lock");
        if current.as_ref().is_none_or(|l| l.version != version) {
            *current = Some(Arc::new(listing));
        }
        version
    }

    fn library_version(&self) -> String {
        self.media.listing().map(|l| l.version.clone()).unwrap_or_else(|| {
            let tree = self.media.library.read().expect("library lock").tree();
            self.list(tree)
        })
    }

    /// Keep the set of tokens accepted for downloads equal to the sessions of all rooms.
    fn sync_sessions(&self) {
        let current = self.slots.iter().enumerate().flat_map(|(room, slot)| {
            slot.room.session_tokens().map(move |(token, pid)| (token, (room, pid)))
        });
        self.media.sessions.write().expect("sessions lock").replace(current);
    }

    fn shutdown(&mut self) {
        let now = self.clock.now_ms();
        for (i, slot) in self.slots.iter_mut().enumerate() {
            slot.wait_for_link();
            // Nothing of a room removed since the last tick goes into the one added after it.
            slot.check_files(i != MAIN);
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

/// The main room's host: changes the shared folders and rescans the library.
fn is_admin(slots: &[RoomSlot], seat: Seat) -> bool {
    seat.room == MAIN && slots[MAIN].room.is_host(seat.pid)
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
mod tests;

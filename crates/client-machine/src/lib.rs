//! The client's logic as a pure state machine (like the server's room): inputs come in
//! with the time, effects go out. No I/O, no clock, no locks: the drivers in
//! `sppy-client-core` do all of that and bring the results back as inputs.

pub mod api;
mod conn;
pub mod io;
mod item;
pub mod media;
pub mod notice;
mod player;
mod received;
mod report;
mod status;
mod sync;

use std::collections::HashSet;

use api::{LibraryProblem, LocalStatus, Snapshot, UiCommand};
pub use conn::local_connect_addr;
use io::{Effect, Input, MachineSettings};
pub use item::cache_paths;
use sppy_common::weblink::WebLink;
use sppy_proto::{Action, ClientMsg};

/// The reason a connection gives when the server's certificate is not the one the invite
/// link was made for.
pub const PIN_MISMATCH: &str = "the server's certificate does not match the invite link";

pub struct ClientMachine {
    settings: MachineSettings,
    /// Local milliseconds of the input being handled.
    now: u64,
    out: Vec<Effect>,
    conn: conn::Conn,
    player: player::Player,
    items: item::Items,
    follow: sync::Follow,
    reports: report::Reports,
    local: LocalStatus,
    /// Links added here since the app started, on whatever server.
    own_links: HashSet<WebLink>,
    /// Counts the servers this machine was on: see [`ClientMachine::epoch`].
    epoch: u64,
}

impl ClientMachine {
    pub fn new(settings: MachineSettings) -> Self {
        let local = LocalStatus { mode: settings.mode, ..LocalStatus::default() };
        ClientMachine {
            follow: sync::Follow::new(&settings.sync),
            settings,
            now: 0,
            out: Vec::new(),
            conn: conn::Conn::default(),
            player: player::Player::default(),
            items: item::Items::default(),
            reports: report::Reports::default(),
            local,
            own_links: HashSet::new(),
            epoch: 0,
        }
    }

    /// Which server's state the machine holds: it changes whenever the machine leaves a
    /// server. Work started for one server carries it, and its result counts only on it.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn handle(&mut self, now_ms: u64, input: Input) -> Vec<Effect> {
        self.now = now_ms;
        match input {
            Input::Ui(cmd) => self.on_command(cmd),
            Input::Conn(ev) => self.on_conn(ev),
            Input::Relay(relay) => self.on_relay(relay),
            Input::Clock(offset) => self.conn.clock_offset = offset,
            Input::Player(p) => self.on_player(p),
            Input::Download(ev) => self.on_download(ev),
            Input::Located { epoch, .. }
            | Input::Fingerprinted { epoch, .. }
            | Input::SubtitlesFetched { epoch, .. }
            | Input::LibraryFetched { epoch, .. }
            | Input::LibraryLate { epoch }
                if epoch != self.epoch => {}
            Input::Located { item_id, purpose, found, .. } => {
                self.on_located(item_id, purpose, found)
            }
            Input::Fingerprinted { item_id, path, result, .. } => {
                self.on_fingerprinted(item_id, path, result)
            }
            Input::SubtitlesFetched { item_id, .. } => self.on_subtitles_fetched(item_id),
            Input::LibraryFetched { list, .. } => self.on_library_fetched(list),
            Input::LibraryLate { .. } => self.conn.library.problem = Some(LibraryProblem::Late),
            Input::LocalScanned { files } => self.on_local_scanned(files),
            Input::CacheUsed { bytes } => self.local.cache_used_bytes = bytes,
            Input::Tick => self.on_tick(),
        }
        self.flush_report();
        std::mem::take(&mut self.out)
    }

    /// Everything the UI needs to draw, at local time `now_ms`.
    pub fn snapshot(&self, now_ms: u64) -> Snapshot {
        let c = &self.conn;
        Snapshot {
            connection: c.state.clone(),
            me: c.me,
            is_host: c.is_host,
            room: c.room.clone(),
            playlist: c.playlist.clone(),
            playback: c.playback.clone(),
            progress: c.progress.clone(),
            library: c.library.roots.clone(),
            library_problem: c.library.problem,
            invite_token: c.invite_token.clone(),
            server_folders: c.server_folders.clone(),
            player_open: self.player.is_open(),
            link_question: self.link_question(),
            local: self.local.clone(),
            server_offset_ms: c.clock_offset,
            player_position_ms: self.loaded_media().map(|m| m.position(now_ms)),
            broken: self.broken(),
            undo_seek: self.follow.undo().cloned(),
            delay_hint: self.delay_hint(),
            laggards: self.follow.laggards().to_vec(),
        }
    }

    fn on_command(&mut self, cmd: UiCommand) {
        // Most only ask the server for something; the others are carried out here.
        let action = match cmd {
            UiCommand::Connect { address, nickname } => return self.connect(&address, nickname),
            UiCommand::BecomeHostConnect { listen, host_token, nickname, pin } => {
                return self.connect_as_host(listen, host_token, nickname, pin);
            }
            UiCommand::Disconnect => return self.disconnect(),
            UiCommand::Chat(text) => return self.send(ClientMsg::Chat { text }),
            UiCommand::SetReady(ready) => return self.reports.ready = ready,
            UiCommand::Seek(position_ms) => {
                self.seek_room(position_ms);
                return;
            }
            UiCommand::UndoSeek => return self.undo_seek(),
            UiCommand::DismissDelayHint => return self.dismiss_delay_hint(),
            UiCommand::RetryItem => return self.retry_item(),
            UiCommand::OpenPlayer => return self.open_player(),
            UiCommand::RestartPlayer => return self.restart_player(),
            UiCommand::ChooseLocalFile { item_id, path } => {
                return self.choose_local_file(item_id, path);
            }
            UiCommand::AllowLink(link) => return self.allow_link(link),
            UiCommand::SkipLink(id) => return self.skip_link(id),
            UiCommand::SetTrustedSites(sites) => return self.set_trusted_sites(sites),
            UiCommand::ClearCache => return self.clear_cache(),
            UiCommand::SetMediaFolders(folders) => return self.set_media_folders(folders),
            UiCommand::SetMode(mode) => return self.set_mode(mode),
            UiCommand::SetCatchUp(catch_up) => return self.set_catch_up(catch_up),
            UiCommand::SetOffset(offset_ms) => return self.settings.offset_ms = offset_ms,
            UiCommand::SetTrackLanguages(languages) => return self.settings.languages = languages,
            UiCommand::Play => Action::Play { position_ms: None },
            UiCommand::Pause => Action::Pause { position_ms: None },
            UiCommand::SetSpeed(speed) => Action::SetSpeed { speed },
            UiCommand::PlaylistAdd(sources) => {
                self.remember_own_links(&sources);
                Action::PlaylistAdd { sources, after: None }
            }
            UiCommand::PlaylistRemove(item_id) => Action::PlaylistRemove { item_id },
            UiCommand::PlaylistMove { item_id, after } => Action::PlaylistMove { item_id, after },
            UiCommand::PlaylistSelect(item_id) => Action::PlaylistSelect { item_id },
            UiCommand::PlaylistShuffle => Action::PlaylistShuffle,
            UiCommand::SetWatched(item_id, watched) => Action::SetWatched { item_id, watched },
            UiCommand::SetRepeat(repeat) => Action::SetRepeat { repeat },
            UiCommand::SetLagPolicy(policy) => Action::SetLagPolicy { policy },
            UiCommand::SetReadyCheck(on) => Action::SetReadyCheck { on },
            UiCommand::SetControlMode(mode) => Action::SetControlMode { mode },
            UiCommand::SetCanControl(participant_id, allowed) => {
                Action::SetCanControl { participant_id, allowed }
            }
            UiCommand::Kick(participant_id) => Action::Kick { participant_id },
            UiCommand::RotateInvite => Action::RotateInvite,
            UiCommand::AddServerFolder { path, name } => Action::AddMediaFolder { path, name },
            UiCommand::RemoveServerFolder { name } => Action::RemoveMediaFolder { name },
            UiCommand::RescanLibrary => Action::RescanLibrary,
            UiCommand::SetWait(participant_id, wait) => Action::SetWait { participant_id, wait },
            UiCommand::StartWithoutWaiting => Action::StartWithoutWaiting,
        };
        self.request(action);
    }

    // Hooks the player, item and sync parts fill in.

    fn current_item_id(&self) -> Option<sppy_proto::ItemId> {
        self.conn.playback.as_ref().and_then(|p| p.item_id)
    }

    pub(crate) fn on_joined(&mut self) {
        self.player_on_joined();
        self.items_on_joined();
    }

    pub(crate) fn on_playback_changed(&mut self) {
        self.reports_on_playback();
        self.follow_on_playback();
        self.apply_playback();
        self.follow_room();
    }

    pub(crate) fn on_playlist_changed(&mut self) {
        self.items_on_playlist_changed();
    }

    fn on_tick(&mut self) {
        self.items_on_tick();
        self.follow_on_tick();
    }

    pub(crate) fn on_item_left(&mut self) {
        self.follow_on_item_left();
    }
    pub(crate) fn on_load_issued(&mut self) {
        self.follow_on_load_issued();
    }
    pub(crate) fn on_player_event(&mut self, ev: sppy_player_types::PlayerEvent) {
        self.follow_before_event(&ev);
        self.on_media_event(&ev);
        self.follow_event(&ev);
    }
    pub(crate) fn player_command_failed(
        &mut self,
        cmd: &sppy_player_types::PlayerCmd,
        message: String,
    ) {
        self.load_refused(cmd, message);
        self.follow_command_failed(cmd);
    }
    pub(crate) fn on_denied(&mut self, req: sppy_proto::ReqId) {
        self.follow_on_denied(req);
    }
    pub(crate) fn offer_undo(
        &mut self,
        actor: Option<sppy_proto::ParticipantId>,
        from_ms: u64,
        to_ms: u64,
    ) {
        self.follow_offer_undo(actor, from_ms, to_ms);
    }
}

//! The client's logic as a pure state machine (like the server's room): inputs come in
//! with the time, effects go out. No I/O, no clock, no locks: the drivers in
//! `sppy-client-core` do all of that and bring the results back as inputs.

pub mod api;
mod conn;
pub mod io;
pub mod media;
pub mod notice;

use api::{LocalStatus, Snapshot, UiCommand};
pub use conn::local_connect_addr;
use io::{Effect, Input, MachineSettings};

/// The reason a connection gives when the server's certificate is not the one the invite
/// link was made for.
pub const PIN_MISMATCH: &str = "the server's certificate does not match the invite link";

pub struct ClientMachine {
    settings: MachineSettings,
    /// Local milliseconds of the input being handled.
    now: u64,
    out: Vec<Effect>,
    conn: conn::Conn,
    local: LocalStatus,
}

impl ClientMachine {
    pub fn new(settings: MachineSettings) -> Self {
        let local = LocalStatus { mode: settings.mode, ..LocalStatus::default() };
        ClientMachine { settings, now: 0, out: Vec::new(), conn: conn::Conn::default(), local }
    }

    pub fn handle(&mut self, now_ms: u64, input: Input) -> Vec<Effect> {
        self.now = now_ms;
        match input {
            Input::Ui(cmd) => self.on_command(cmd),
            Input::Conn(ev) => self.on_conn(ev),
            Input::Relay(relay) => self.on_relay(relay),
            Input::Clock(offset) => self.conn.clock_offset = offset,
            _ => {}
        }
        std::mem::take(&mut self.out)
    }

    /// Everything the UI needs to draw, at local time `now_ms`.
    pub fn snapshot(&self, now_ms: u64) -> Snapshot {
        let _ = now_ms;
        let c = &self.conn;
        Snapshot {
            connection: c.state.clone(),
            me: c.me,
            is_host: c.is_host,
            room: c.room.clone(),
            playlist: c.playlist.clone(),
            playback: c.playback.clone(),
            progress: c.progress.clone(),
            library: c.library.clone(),
            invite_token: c.invite_token.clone(),
            server_folders: c.server_folders.clone(),
            chat_history: c.chat_history.clone(),
            local: self.local.clone(),
            server_offset_ms: c.clock_offset,
            ..Snapshot::default()
        }
    }

    fn on_command(&mut self, cmd: UiCommand) {
        match cmd {
            UiCommand::Connect { address, nickname } => self.connect(&address, nickname),
            UiCommand::BecomeHostConnect { listen, host_token, nickname, pin } => {
                self.connect_as_host(listen, host_token, nickname, pin)
            }
            UiCommand::Disconnect => self.disconnect(),
            UiCommand::Play
            | UiCommand::Pause
            | UiCommand::SetSpeed(_)
            | UiCommand::PlaylistAdd(_)
            | UiCommand::PlaylistRemove(_)
            | UiCommand::PlaylistMove { .. }
            | UiCommand::PlaylistSelect(_)
            | UiCommand::PlaylistShuffle
            | UiCommand::SetWatched(..)
            | UiCommand::SetRepeat(_)
            | UiCommand::Chat(_)
            | UiCommand::SetLagPolicy(_)
            | UiCommand::SetReadyCheck(_)
            | UiCommand::SetReady(_)
            | UiCommand::SetControlMode(_)
            | UiCommand::SetCanControl(..)
            | UiCommand::Kick(_)
            | UiCommand::RotateInvite
            | UiCommand::AddServerFolder { .. }
            | UiCommand::RemoveServerFolder { .. }
            | UiCommand::RescanLibrary
            | UiCommand::StartWithoutWaiting => self.on_request_command(cmd),
            _ => {}
        }
    }

    // Hooks the player, item and sync parts fill in.

    pub(crate) fn on_joined(&mut self) {}
    pub(crate) fn on_playback_changed(&mut self) {}
    pub(crate) fn on_room_changed(&mut self) {}
    pub(crate) fn on_playlist_changed(&mut self) {}
    pub(crate) fn on_denied(&mut self, _req: sppy_proto::ReqId) {}
    pub(crate) fn leave_server_media(&mut self) {}
    pub(crate) fn osd(&mut self, _text: &str) {}
    pub(crate) fn offer_undo(
        &mut self,
        _actor: Option<sppy_proto::ParticipantId>,
        _from_ms: u64,
        _to_ms: u64,
    ) {
    }
}

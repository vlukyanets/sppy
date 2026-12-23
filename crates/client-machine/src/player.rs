//! The player's life: started once connected, restarted after a crash (a hung player
//! counts as one), left closed when its user closed it.

use sppy_player_types::{Capabilities, PlayerCmd};
use sppy_proto::{ClientMsg, ItemId, MediaStatus};

use crate::ClientMachine;
use crate::api::UiEvent;
use crate::io::{Effect, PlayerInput};

/// A second crash within this long leaves the player closed.
const CRASH_WINDOW_MS: u64 = 60_000;
const OSD_MS: u64 = 3_000;

#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) enum PlayerState {
    /// Not running (never started, or it could not start).
    #[default]
    None,
    Launching,
    Open {
        capabilities: Capabilities,
    },
    /// Its user closed it (or it kept crashing): only they open it again.
    ClosedByUser,
}

#[derive(Debug, Default)]
pub(crate) struct Player {
    pub state: PlayerState,
    /// When it last crashed and was restarted.
    last_crash_ms: Option<u64>,
    /// The item the room was last told I have no player for.
    no_player_told: Option<ItemId>,
}

impl Player {
    pub fn capabilities(&self) -> Option<Capabilities> {
        match self.state {
            PlayerState::Open { capabilities } => Some(capabilities),
            _ => None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.capabilities().is_some()
    }
}

impl ClientMachine {
    /// Ask the player for something, if it is there to ask.
    pub(crate) fn player_cmd(&mut self, cmd: PlayerCmd) {
        if self.player.is_open() {
            self.out.push(Effect::Player(cmd));
        }
    }

    pub(crate) fn osd(&mut self, text: &str) {
        self.player_cmd(PlayerCmd::Osd { text: text.to_owned(), duration_ms: OSD_MS });
    }

    pub(crate) fn ensure_player(&mut self) {
        if matches!(self.player.state, PlayerState::Open { .. } | PlayerState::Launching) {
            return;
        }
        self.player.state = PlayerState::Launching;
        self.out.push(Effect::LaunchPlayer);
    }

    /// A new participant on the server knows nothing of my player yet, and a word sent
    /// while the connection was down may be lost: tell it again.
    pub(crate) fn player_on_joined(&mut self) {
        self.player.no_player_told = None;
        if self.player.state == PlayerState::None {
            self.ensure_player();
        }
        self.tell_no_player();
    }

    /// Without a player, tell the room so for the current item, once: otherwise the server
    /// counts me as loading it, and every start waits for me.
    pub(crate) fn tell_no_player(&mut self) {
        if matches!(self.player.state, PlayerState::Open { .. } | PlayerState::Launching) {
            return;
        }
        let Some(item_id) = self.current_item_id() else { return };
        if self.player.no_player_told != Some(item_id) {
            self.player.no_player_told = Some(item_id);
            self.send(ClientMsg::SetStatus { item_id, status: MediaStatus::PlayerClosed });
        }
    }

    pub(crate) fn on_player(&mut self, input: PlayerInput) {
        match input {
            PlayerInput::Launched { capabilities } => {
                if self.player.state != PlayerState::Launching {
                    return;
                }
                self.player.state = PlayerState::Open { capabilities };
                self.player.no_player_told = None;
                self.on_player_opened();
            }
            PlayerInput::LaunchFailed { not_installed, message } => {
                if self.player.state != PlayerState::Launching {
                    return;
                }
                self.player.state = PlayerState::None;
                let text = match not_installed {
                    Some((player, path)) => format!(
                        "{player} not found ({path}): install {player} or set its path in Settings"
                    ),
                    None => format!("Cannot start the player: {message}"),
                };
                self.emit(UiEvent::PlayerUnavailable(text));
                self.tell_no_player();
            }
            PlayerInput::Event(ev) => {
                if self.player.is_open() {
                    self.on_player_event(ev);
                }
            }
            PlayerInput::CommandFailed { cmd, timed_out: true, message } => {
                if !self.player.is_open() {
                    return;
                }
                tracing::warn!("the player did not answer {cmd:?}: {message}; restarting it");
                self.out.push(Effect::KillPlayer);
                self.player.state = PlayerState::None;
                self.player_crashed(None);
            }
            PlayerInput::CommandFailed { cmd, timed_out: false, message } => {
                tracing::debug!("player command {cmd:?} failed: {message}");
                self.player_command_failed(&cmd);
            }
            PlayerInput::Gone { code } => {
                if !self.player.is_open() {
                    return;
                }
                self.player.state = PlayerState::None;
                if code == Some(0) {
                    self.player_closed();
                } else {
                    self.player_crashed(code);
                }
            }
        }
    }

    fn player_crashed(&mut self, code: Option<i32>) {
        let recent =
            self.player.last_crash_ms.is_some_and(|t| self.now.saturating_sub(t) < CRASH_WINDOW_MS);
        if recent {
            tracing::warn!("player crashed again (exit code {code:?})");
            self.player_closed();
        } else {
            tracing::warn!("player crashed (exit code {code:?}), restarting");
            self.player.last_crash_ms = Some(self.now);
            self.player_lost();
            self.ensure_player();
        }
    }

    /// Closed by its user: the room hears it at once, and it stays closed.
    fn player_closed(&mut self) {
        self.player.state = PlayerState::ClosedByUser;
        if let Some(item_id) = self.loaded_item() {
            self.send(ClientMsg::SetStatus { item_id, status: MediaStatus::PlayerClosed });
            self.player.no_player_told = Some(item_id);
        }
        self.player_lost();
    }

    pub(crate) fn open_player(&mut self) {
        if self.player.state == PlayerState::ClosedByUser {
            self.player.state = PlayerState::None;
        }
        self.ensure_player();
    }

    /// Kill it and start a new one with the launcher's current settings.
    pub(crate) fn restart_player(&mut self) {
        if self.player.state == PlayerState::Launching {
            return;
        }
        if self.player.is_open() {
            self.out.push(Effect::KillPlayer);
            self.player_lost();
        }
        self.player.state = PlayerState::None;
        self.player.last_crash_ms = None;
        self.ensure_player();
    }
}

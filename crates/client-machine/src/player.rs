//! The player's life: started once connected, restarted after a crash (a hung player
//! counts as one), left closed when its user closed it.

use sppy_player_types::{Capabilities, PlayerCmd, PlayerEvent};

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

#[derive(Debug)]
pub(crate) struct Player {
    pub state: PlayerState,
    /// Whether it is paused and how fast it runs, as it last reported. mpv keeps both
    /// when it opens another item and says nothing of them then, as they do not change; a
    /// player that does not keep them (VLC) reports both before `FileLoaded`.
    pub paused: bool,
    pub speed: f64,
    /// When it last crashed and was restarted.
    last_crash_ms: Option<u64>,
    /// A restart was asked for while it was starting: with the settings of before.
    restart_once_up: bool,
}

impl Default for Player {
    fn default() -> Player {
        Player {
            state: PlayerState::None,
            paused: true,
            speed: 1.0,
            last_crash_ms: None,
            restart_once_up: false,
        }
    }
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

    pub(crate) fn player_on_joined(&mut self) {
        if self.player.state == PlayerState::None {
            self.ensure_player();
        }
    }

    pub(crate) fn on_player(&mut self, input: PlayerInput) {
        match input {
            PlayerInput::Launched { capabilities } => {
                if self.player.state != PlayerState::Launching {
                    return;
                }
                if self.player.restart_once_up {
                    self.out.push(Effect::KillPlayer);
                    self.launch_again();
                    return;
                }
                self.player.state = PlayerState::Open { capabilities };
                // Players are started paused.
                self.player.paused = true;
                self.player.speed = 1.0;
                self.on_player_opened();
            }
            PlayerInput::LaunchFailed { not_installed, message } => {
                if self.player.state != PlayerState::Launching {
                    return;
                }
                if self.player.restart_once_up {
                    self.launch_again();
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
            }
            PlayerInput::Event(ev) => {
                if self.player.is_open() {
                    match ev {
                        PlayerEvent::Pause(paused) => self.player.paused = paused,
                        PlayerEvent::Speed(speed) => self.player.speed = speed,
                        _ => {}
                    }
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
                self.player_command_failed(&cmd, message);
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

    /// Closed by its user: it stays closed.
    fn player_closed(&mut self) {
        self.player.state = PlayerState::ClosedByUser;
        self.player_lost();
    }

    pub(crate) fn open_player(&mut self) {
        if self.player.state == PlayerState::ClosedByUser {
            self.player.state = PlayerState::None;
        }
        self.ensure_player();
    }

    /// The one that was starting has the settings of before: another one instead.
    fn launch_again(&mut self) {
        self.player.restart_once_up = false;
        self.player.last_crash_ms = None;
        self.player.state = PlayerState::None;
        self.ensure_player();
    }

    /// Kill it and start a new one with the launcher's current settings.
    pub(crate) fn restart_player(&mut self) {
        if self.player.state == PlayerState::Launching {
            self.player.restart_once_up = true;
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

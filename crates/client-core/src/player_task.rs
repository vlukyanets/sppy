//! The player in a task of its own: the client sends it commands and never waits for them.
//! A command the player does not answer in time is reported, so that the client can treat
//! the player as crashed instead of freezing with it.

use std::collections::VecDeque;
use std::time::Duration;

use futures_util::FutureExt;
use sppy_player::{Capabilities, Player, PlayerCmd, PlayerEvent};
use tokio::sync::mpsc;

/// How long a player has to answer a command.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerTaskEvent {
    Event(PlayerEvent),
    /// A command failed or did not answer in time; the task stays alive.
    CommandFailed {
        cmd: PlayerCmd,
        timed_out: bool,
        message: String,
    },
    /// The player's events ended; `code` from its last `Exited`.
    Gone {
        code: Option<i32>,
    },
}

/// Sends commands to the player task. Dropping it ends the task at once, even in the
/// middle of a command the player does not answer, and so drops (kills) the player.
pub struct PlayerTaskHandle {
    tx: mpsc::UnboundedSender<PlayerCmd>,
    capabilities: Capabilities,
    task: tokio::task::AbortHandle,
}

impl Drop for PlayerTaskHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl PlayerTaskHandle {
    pub fn send(&self, cmd: PlayerCmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn capabilities(&self) -> Capabilities {
        self.capabilities
    }
}

pub fn spawn_player_task<P: Player>(
    player: P,
    timeout: Duration,
) -> (PlayerTaskHandle, mpsc::UnboundedReceiver<PlayerTaskEvent>) {
    let (tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let capabilities = player.capabilities();
    let task = tokio::spawn(run(player, timeout, cmd_rx, ev_tx)).abort_handle();
    (PlayerTaskHandle { tx, capabilities, task }, ev_rx)
}

/// Queue a command; a newer seek or speed change replaces one still waiting, as only the
/// latest of them matters.
fn push(queue: &mut VecDeque<PlayerCmd>, cmd: PlayerCmd) {
    let same_kind = |queued: &PlayerCmd| {
        matches!(
            (queued, &cmd),
            (PlayerCmd::Seek(_), PlayerCmd::Seek(_))
                | (PlayerCmd::SetSpeed(_), PlayerCmd::SetSpeed(_))
        )
    };
    queue.retain(|queued| !same_kind(queued));
    queue.push_back(cmd);
}

/// The next command to run: a message on screen waits for the commands that keep the
/// player in step, since a slow player would start or stop that much later behind it.
fn next_command(queue: &mut VecDeque<PlayerCmd>) -> Option<PlayerCmd> {
    let i = queue.iter().position(|c| !matches!(c, PlayerCmd::Osd { .. })).unwrap_or(0);
    queue.remove(i)
}

async fn execute<P: Player>(player: &mut P, cmd: &PlayerCmd) -> sppy_player::PlayerResult {
    match cmd {
        PlayerCmd::Load { media, subtitles } => player.load(media.clone(), subtitles.clone()).await,
        PlayerCmd::SetTrackLanguages(languages) => player.set_track_languages(languages).await,
        PlayerCmd::Play => player.play().await,
        PlayerCmd::Pause => player.pause().await,
        PlayerCmd::Seek(position_ms) => player.seek(*position_ms).await,
        PlayerCmd::SetSpeed(speed) => player.set_speed(*speed).await,
        PlayerCmd::Osd { text, duration_ms } => player.osd(text, *duration_ms).await,
    }
}

struct Events {
    tx: mpsc::UnboundedSender<PlayerTaskEvent>,
    exit_code: Option<i32>,
}

impl Events {
    /// Pass one player event on; false once the player is gone.
    fn forward(&mut self, ev: Option<PlayerEvent>) -> bool {
        match ev {
            Some(PlayerEvent::Exited { code }) => self.exit_code = code,
            Some(ev) => {
                let _ = self.tx.send(PlayerTaskEvent::Event(ev));
            }
            None => {
                let _ = self.tx.send(PlayerTaskEvent::Gone { code: self.exit_code });
                return false;
            }
        }
        true
    }
}

async fn run<P: Player>(
    mut player: P,
    timeout: Duration,
    mut cmd_rx: mpsc::UnboundedReceiver<PlayerCmd>,
    tx: mpsc::UnboundedSender<PlayerTaskEvent>,
) {
    let mut events = Events { tx, exit_code: None };
    let mut queue = VecDeque::new();
    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            push(&mut queue, cmd);
        }
        // What the player said meanwhile goes first, so that a steady flow of commands
        // does not hold its events back.
        while let Some(ev) = player.next_event().now_or_never() {
            if !events.forward(ev) {
                return;
            }
        }
        if let Some(cmd) = next_command(&mut queue) {
            let failure = match tokio::time::timeout(timeout, execute(&mut player, &cmd)).await {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some((false, e.to_string())),
                Err(_) => Some((true, format!("the player did not answer in {timeout:?}"))),
            };
            if let Some((timed_out, message)) = failure {
                let _ = events.tx.send(PlayerTaskEvent::CommandFailed { cmd, timed_out, message });
            }
            continue;
        }
        tokio::select! {
            cmd = cmd_rx.recv() => match cmd {
                Some(cmd) => push(&mut queue, cmd),
                None => return,
            },
            ev = player.next_event() => if !events.forward(ev) {
                return;
            },
        }
    }
}

//! Player abstraction and backends (mpv, VLC). The only crate that knows concrete players.

pub mod any;
mod languages;
pub mod mpv;
mod process;
mod proxy;
pub mod vlc;
pub mod ytdl;

#[cfg(feature = "fake")]
pub mod fake;

use std::future::Future;

pub use sppy_player_types::*;

#[derive(Debug, Clone, thiserror::Error)]
pub enum PlayerError {
    #[error("cannot launch player: {0}")]
    Launch(String),
    /// The player program does not exist (not installed or wrong path).
    #[error("{player} not found: {path}")]
    NotInstalled { player: &'static str, path: String },
    #[error("player IPC error: {0}")]
    Ipc(String),
    #[error("player is gone")]
    Gone,
}

pub type PlayerResult<T = ()> = Result<T, PlayerError>;

/// A running player instance controlled by sppy.
pub trait Player: Send + 'static {
    fn capabilities(&self) -> Capabilities;
    /// Carry out a command; done once the player has taken it.
    fn run(&mut self, cmd: PlayerCmd) -> impl Future<Output = PlayerResult> + Send;
    /// Next raw event; `None` once the player is gone.
    fn next_event(&mut self) -> impl Future<Output = Option<PlayerEvent>> + Send;
}

/// Starts player instances (used for the initial launch and for restarts).
pub trait PlayerLauncher: Send + Sync + 'static {
    type P: Player;
    fn launch(&self) -> impl Future<Output = PlayerResult<Self::P>> + Send;
}

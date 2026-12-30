//! Player abstraction and backends (mpv, VLC). The only crate that knows concrete players.

pub mod any;
mod languages;
pub mod mpv;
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
    fn load(
        &mut self,
        media: MediaSource,
        subtitles: Vec<MediaSource>,
    ) -> impl Future<Output = PlayerResult> + Send;
    /// Preferred languages for the next `load` to pick the audio and subtitle tracks
    /// inside the file; empty lists leave the choice to the player.
    fn set_track_languages(
        &mut self,
        languages: &TrackLanguages,
    ) -> impl Future<Output = PlayerResult> + Send;
    fn play(&mut self) -> impl Future<Output = PlayerResult> + Send;
    fn pause(&mut self) -> impl Future<Output = PlayerResult> + Send;
    /// Exact seek to an absolute position.
    fn seek(&mut self, position_ms: u64) -> impl Future<Output = PlayerResult> + Send;
    fn set_speed(&mut self, speed: f64) -> impl Future<Output = PlayerResult> + Send;
    fn osd(&mut self, text: &str, duration_ms: u64) -> impl Future<Output = PlayerResult> + Send;
    /// Next raw event; `None` once the player is gone.
    fn next_event(&mut self) -> impl Future<Output = Option<PlayerEvent>> + Send;
}

/// Starts player instances (used for the initial launch and for restarts).
pub trait PlayerLauncher: Send + Sync + 'static {
    type P: Player;
    fn launch(&self) -> impl Future<Output = PlayerResult<Self::P>> + Send;
}

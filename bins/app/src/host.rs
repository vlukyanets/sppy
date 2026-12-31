//! "Become host": run the embedded server inside the app.

use std::path::PathBuf;
use std::time::Duration;

use sppy_common::config::{MediaRoot, ServerConfig};
use sppy_server::{ServerError, ServerHandle};

use crate::job::Job;

/// The embedded server.
#[derive(Default)]
pub enum Hosting {
    #[default]
    Off,
    /// `join`: its room is joined once it is up, unless its user went elsewhere meanwhile.
    Starting {
        job: Job<Result<ServerHandle, NotStarted>>,
        join: bool,
        /// The folders it was started with: Settings may change them meanwhile.
        media: Vec<MediaRoot>,
        /// Its other end goes once the server before this one has stopped.
        before: tokio::sync::oneshot::Receiver<()>,
    },
    Running(ServerHandle),
    /// It saves the room, and has the port and the room's files until it has stopped.
    Stopping(tokio::task::JoinHandle<()>),
}

/// How long a server waits for the one before it: longer than its disk may take.
const BEFORE_STOPS: Duration = Duration::from_secs(15);

/// Why the embedded server did not start.
pub struct NotStarted {
    pub why: String,
    /// The server before it, which still has the port and the room's files.
    pub before: Option<tokio::task::JoinHandle<()>>,
}

impl From<String> for NotStarted {
    fn from(why: String) -> NotStarted {
        NotStarted { why, before: None }
    }
}

/// Wait for the server before to stop.
pub async fn stopped(before: tokio::task::JoinHandle<()>) -> Result<(), NotStarted> {
    stopped_within(before, BEFORE_STOPS).await
}

async fn stopped_within(
    mut before: tokio::task::JoinHandle<()>,
    limit: Duration,
) -> Result<(), NotStarted> {
    if tokio::time::timeout(limit, &mut before).await.is_ok() {
        return Ok(());
    }
    let why = "the one before has not stopped yet, its disk does not answer. Try again later";
    Err(NotStarted { why: why.into(), before: Some(before) })
}

pub async fn become_host(
    cfg: ServerConfig,
    data_dir: PathBuf,
) -> Result<ServerHandle, ServerError> {
    sppy_server::start(embedded(cfg), data_dir).await
}

/// The server as the app runs it. Its folders are "My media folders", changed in the
/// app's Settings; over the network nobody may change them (its host link never leaves
/// this computer, and with it anyone could have shared any folder here).
fn embedded(cfg: ServerConfig) -> ServerConfig {
    ServerConfig { allow_remote_media_changes: false, media_root: None, ..cfg }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a disk that hangs it would be waited for without end, with nothing said. It keeps
    /// the port: the next try waits for it again.
    #[tokio::test]
    async fn a_server_that_does_not_stop_is_not_waited_for_without_end() {
        let hung = tokio::spawn(std::future::pending());
        let failed = stopped_within(hung, Duration::from_millis(10)).await.unwrap_err();
        assert!(failed.why.contains("does not answer"), "{}", failed.why);
        let before = failed.before.expect("still known");
        assert!(!before.is_finished());
        assert!(stopped_within(tokio::spawn(async {}), Duration::from_secs(10)).await.is_ok());
    }

    /// Nobody changes the folders of the app's own server over the network, whatever
    /// client.toml says: its host link never leaves this computer, and with it anyone
    /// could have shared any folder here.
    #[test]
    fn the_embedded_server_keeps_its_folders_to_itself() {
        let cfg = ServerConfig {
            allow_remote_media_changes: true,
            media_root: Some("/".into()),
            ..ServerConfig::default()
        };
        let cfg = embedded(cfg);
        assert!(!cfg.allow_remote_media_changes);
        assert_eq!(cfg.media_root, None);
    }
}

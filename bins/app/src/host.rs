//! "Become host": run the embedded server inside the app.

use std::path::PathBuf;

use sppy_common::config::ServerConfig;
use sppy_server::{ServerError, ServerHandle};

use crate::job::Job;

/// The embedded server.
#[derive(Default)]
pub enum Hosting {
    #[default]
    Off,
    /// `join`: its room is joined once it is up, unless its user went elsewhere meanwhile.
    Starting {
        job: Job<Result<ServerHandle, String>>,
        join: bool,
        /// Its other end goes once the server before this one has stopped.
        before: tokio::sync::oneshot::Receiver<()>,
    },
    Running(ServerHandle),
    /// It saves the room, and has the port and the room's files until it has stopped.
    Stopping(tokio::task::JoinHandle<()>),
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

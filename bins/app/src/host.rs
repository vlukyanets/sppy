//! "Become host": run the embedded server inside the app.

use std::path::PathBuf;

use sppy_common::config::ServerConfig;
use sppy_server::{ServerError, ServerHandle};

pub async fn become_host(
    cfg: ServerConfig,
    data_dir: PathBuf,
) -> Result<ServerHandle, ServerError> {
    sppy_server::start(embedded(cfg), data_dir).await
}

/// The server as the app runs it. Its folders are "My media folders", changed in the
/// app's Settings; over the network nobody may change them (its host link never leaves
/// this computer, and with it anyone could have shared any folder here). It takes only
/// encrypted connections: its links are, and no TLS proxy stands in front of it.
fn embedded(cfg: ServerConfig) -> ServerConfig {
    ServerConfig {
        allow_remote_media_changes: false,
        media_root: None,
        allow_unencrypted: false,
        ..cfg
    }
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

    /// An `allow_unencrypted = true` left in client.toml from before 0.6.2 opens nothing.
    #[test]
    fn the_embedded_server_takes_only_encrypted_connections() {
        let cfg = ServerConfig { allow_unencrypted: true, ..ServerConfig::default() };
        assert!(!embedded(cfg).allow_unencrypted);
    }
}

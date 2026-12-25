//! Server configuration (`server.toml`, or the `[host]` section of the client config).

use std::net::SocketAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// One configured media folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaRoot {
    pub name: String,
    pub path: PathBuf,
}

/// Server settings (spec §10). Every field has a default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub listen: SocketAddr,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_address: Option<String>,
    pub max_participants: usize,
    pub resume_grace_secs: u64,
    /// 0 = never hold the room for a stalled participant.
    pub stall_hold_secs: u32,
    pub resume_buffer_secs: u32,
    pub media: Vec<MediaRoot>,
    /// Share also what symbolic links in the shared folders lead to outside of them.
    pub allow_outside_links: bool,
    /// Let the host add and remove shared folders from the app (saved into this file).
    pub allow_remote_media_changes: bool,
    /// Folders added from the app must be inside this one. The headless server refuses
    /// to add any without it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_root: Option<PathBuf>,
    /// Shown to everyone who joins, in their chat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motd: Option<String>,
    /// Connections with a token one address may have open at once (as many more, but at
    /// most 32, may still be on their way in); 0 = no limit, for those either (behind a
    /// proxy, all come from the proxy's address).
    pub max_connections_per_ip: usize,
    /// Undocumented; tests delay the background fingerprint pass with it.
    #[doc(hidden)]
    #[serde(skip_serializing_if = "is_zero")]
    pub hash_delay_ms: u64,
    /// Undocumented; tests shorten it.
    #[doc(hidden)]
    #[serde(skip_serializing_if = "is_default_ping_timeout")]
    pub ping_timeout_ms: u64,
    /// Undocumented; tests shorten it. How long a request's headers may take.
    #[doc(hidden)]
    #[serde(skip_serializing_if = "is_default_header_timeout")]
    pub header_timeout_ms: u64,
}

const DEFAULT_PING_TIMEOUT_MS: u64 = 10_000;
const DEFAULT_HEADER_TIMEOUT_MS: u64 = 10_000;

fn is_default_header_timeout(v: &u64) -> bool {
    *v == DEFAULT_HEADER_TIMEOUT_MS
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

fn is_default_ping_timeout(v: &u64) -> bool {
    *v == DEFAULT_PING_TIMEOUT_MS
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            listen: SocketAddr::from(([0, 0, 0, 0], 8740)),
            public_address: None,
            max_participants: 8,
            resume_grace_secs: 60,
            stall_hold_secs: 10,
            resume_buffer_secs: 10,
            media: Vec::new(),
            allow_outside_links: false,
            allow_remote_media_changes: true,
            media_root: None,
            motd: None,
            max_connections_per_ip: 64,
            hash_delay_ms: 0,
            ping_timeout_ms: DEFAULT_PING_TIMEOUT_MS,
            header_timeout_ms: DEFAULT_HEADER_TIMEOUT_MS,
        }
    }
}

impl ServerConfig {
    pub fn from_toml(s: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(s)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("server config always serializes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_from_empty_toml() {
        let c = ServerConfig::from_toml("").unwrap();
        assert_eq!(c.listen, "0.0.0.0:8740".parse().unwrap());
        assert_eq!(c.public_address, None);
        assert_eq!(c.max_participants, 8);
        assert_eq!(c.resume_grace_secs, 60);
        assert_eq!(c.stall_hold_secs, 10);
        assert_eq!(c.resume_buffer_secs, 10);
        assert!(c.media.is_empty());
        assert!(!c.allow_outside_links);
        assert!(c.allow_remote_media_changes);
        assert_eq!(c.ping_timeout_ms, 10_000);
        assert_eq!(c.motd, None);
    }

    #[test]
    fn config_parses_media_roots() {
        let c = ServerConfig::from_toml(
            r#"
            listen = "127.0.0.1:9000"
            public_address = "box.ts.net:9000"
            stall_hold_secs = 0
            motd = "Movie night at 9"

            [[media]]
            name = "Movies"
            path = "/srv/movies"

            [[media]]
            name = "Series"
            path = "/srv/series"
            "#,
        )
        .unwrap();
        assert_eq!(c.listen.port(), 9000);
        assert_eq!(c.public_address.as_deref(), Some("box.ts.net:9000"));
        assert_eq!(c.stall_hold_secs, 0);
        assert_eq!(c.motd.as_deref(), Some("Movie night at 9"));
        assert_eq!(
            c.media,
            vec![
                MediaRoot { name: "Movies".into(), path: "/srv/movies".into() },
                MediaRoot { name: "Series".into(), path: "/srv/series".into() },
            ]
        );
    }

    const EXAMPLE: &str = include_str!("../../../examples/server.toml.example");

    /// server.toml.example in the repository shows every setting at its default, and its
    /// commented samples are settings too.
    #[test]
    fn the_example_config_is_complete_and_current() {
        assert_eq!(ServerConfig::from_toml(EXAMPLE).unwrap(), ServerConfig::default());

        let samples: String = EXAMPLE
            .lines()
            .map(|l| match l.strip_prefix("# ") {
                Some(rest)
                    if rest.starts_with("[[")
                        || rest.split_once(" = ").is_some_and(|(k, _)| {
                            k.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                        }) =>
                {
                    rest
                }
                _ => l,
            })
            .map(|l| format!("{l}\n"))
            .collect();
        let shown: toml::Table = toml::from_str(&samples).unwrap();
        let with_samples = ServerConfig::from_toml(&samples).unwrap();
        assert!(with_samples.public_address.is_some() && with_samples.motd.is_some());
        assert!(with_samples.media_root.is_some() && with_samples.media.len() == 1);
        let all = toml::Table::try_from(&with_samples).unwrap();
        let mut keys: Vec<&String> = shown.keys().collect();
        let mut known: Vec<&String> = all.keys().collect();
        keys.sort();
        known.sort();
        assert_eq!(keys, known, "every setting is in the example, and nothing else");
    }

    #[test]
    fn config_rejects_unknown_types() {
        assert!(ServerConfig::from_toml("max_participants = \"many\"").is_err());
    }

    #[test]
    fn config_roundtrips_through_toml() {
        let c = ServerConfig::from_toml("[[media]]\nname = \"M\"\npath = \"/m\"\n").unwrap();
        assert_eq!(ServerConfig::from_toml(&c.to_toml()).unwrap(), c);
    }
}

//! Server configuration (shared type lives in `sppy-common`).

pub use sppy_common::config::{MediaRoot, ServerConfig};
use sppy_proto::RoomSettings;

use crate::room::RoomConfig;

/// A longer message of the day is cut: it goes to everyone on every join.
pub const MAX_MOTD_CHARS: usize = 1000;

/// Room parameters derived from the server configuration.
pub fn room_config(cfg: &ServerConfig, room_id: sppy_proto::RoomId) -> RoomConfig {
    let motd = cfg.motd.as_deref().map(str::trim).filter(|m| !m.is_empty());
    RoomConfig {
        room_id,
        max_participants: cfg.max_participants,
        resume_grace_ms: cfg.resume_grace_secs * 1000,
        settings: RoomSettings {
            stall_hold_secs: cfg.stall_hold_secs,
            resume_buffer_secs: cfg.resume_buffer_secs,
        },
        motd: motd.map(|m| m.chars().take(MAX_MOTD_CHARS).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_config_from_defaults() {
        let rc = room_config(&ServerConfig::default(), sppy_proto::RoomId::main());
        assert_eq!(rc.max_participants, 8);
        assert_eq!(rc.resume_grace_ms, 60_000);
        assert_eq!(rc.settings, RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 });
        assert_eq!(rc.motd, None);
    }

    #[test]
    fn the_message_of_the_day_is_trimmed_and_bounded() {
        let with = |motd: &str| {
            let cfg = ServerConfig { motd: Some(motd.into()), ..ServerConfig::default() };
            room_config(&cfg, sppy_proto::RoomId::main()).motd
        };
        assert_eq!(with("  Hi!\n").as_deref(), Some("Hi!"));
        assert_eq!(with(" \n "), None);
        let long = with(&"ж".repeat(5000)).unwrap();
        assert_eq!(long.chars().count(), MAX_MOTD_CHARS);
    }
}

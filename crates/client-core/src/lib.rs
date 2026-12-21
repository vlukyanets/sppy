//! sppy client without UI: connection, media delivery, sync loop, player supervision.

pub mod api;
pub mod cache;
pub mod config;
pub mod connection;
pub mod download;
pub mod link;
pub mod local_index;
mod locate;
pub mod media;
pub mod netaddr;
pub mod notice;
pub mod player_task;
pub mod relay;
mod runner;
pub mod tls;
pub mod update;

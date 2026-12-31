//! Protocol message and state types for sppy. No I/O.

mod action;
mod ids;
mod library;
mod messages;
mod notice;
#[cfg(feature = "samples")]
pub mod samples;
mod state;

pub use action::*;
pub use ids::*;
pub use library::*;
pub use messages::*;
pub use notice::*;
pub use state::*;

/// Wire protocol version. A mismatch is rejected during the handshake.
pub const PROTOCOL_VERSION: u32 = 11;

/// The longest nickname a server takes, in characters (after trimming spaces).
pub const MAX_NICKNAME_CHARS: usize = 32;

/// The longest chat message a server takes, in characters.
pub const MAX_CHAT_CHARS: usize = 500;

/// The largest message a client takes. Only the library comes near: about 200 000 files.
pub const MAX_SERVER_MESSAGE_BYTES: usize = 64 << 20;

/// Default TCP port of an sppy server.
pub const DEFAULT_PORT: u16 = 8740;

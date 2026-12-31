//! Plain player types: what to open, what a player reports, what it is asked to do. No
//! I/O and no async, so that the client machine can use them.

use std::path::PathBuf;

/// What to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaSource {
    Path(PathBuf),
    /// A media URL to open as it is (the server's files and subtitles).
    Url(String),
    /// A link someone added: often a page that yt-dlp turns into the media URLs.
    Link(String),
}

/// Optional features a backend supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub speed: bool,
    pub sub_add: bool,
    pub osd: bool,
    /// The player reports how much is buffered ahead (`CacheAhead`). Without it a streamed
    /// item counts as ready once it is open and not buffering.
    pub cache_ahead: bool,
}

/// Raw events from the player. Classifying them as "ours" vs "user" happens in client-core.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayerEvent {
    TimePos(u64),
    /// Paused (`true`) or playing. A pause comes right after a `TimePos` with the position
    /// the player stopped at, as well as it knows it: the session takes that position to
    /// the room, so it must not be carried on from an older report.
    Pause(bool),
    Seeked {
        position_ms: u64,
    },
    Speed(f64),
    /// The item is open. A player that does not keep its pause and its speed from the item
    /// before reports both just before this.
    FileLoaded {
        duration_ms: Option<u64>,
        title: Option<String>,
    },
    Buffering(bool),
    CacheAhead {
        ms: u64,
        eof: bool,
    },
    Eof,
    /// The player could not open the media (e.g. yt-dlp failure, missing file).
    LoadFailed {
        message: String,
    },
    Exited {
        code: Option<i32>,
    },
}

/// Preferred track languages, most wanted first (e.g. `["ru", "en"]`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackLanguages {
    pub audio: Vec<String>,
    pub subtitles: Vec<String>,
}

/// A command for the player, as the client machine asks for it.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayerCmd {
    Load {
        media: MediaSource,
        subtitles: Vec<MediaSource>,
    },
    /// Preferred languages for the next `Load` to pick the audio and subtitle tracks inside
    /// the file; empty lists leave the choice to the player.
    SetTrackLanguages(TrackLanguages),
    Play,
    Pause,
    /// Exact seek to an absolute position in ms.
    Seek(u64),
    SetSpeed(f64),
    Osd {
        text: String,
        duration_ms: u64,
    },
}

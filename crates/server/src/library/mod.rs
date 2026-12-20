//! Media library: scan of configured folders, subtitles, file ids, fingerprints (spec §4.6).

mod cache;
mod key;
mod scan;

pub use cache::FingerprintCache;
pub use key::LibraryKey;
pub use scan::{Library, LibraryFile, file_id};

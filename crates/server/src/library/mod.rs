//! Media library: scan of configured folders, subtitles, file ids, fingerprints (spec §4.6).

mod cache;
mod duration;
mod key;
mod natural;
mod places;
mod scan;

pub use cache::FingerprintCache;
pub use key::LibraryKey;
pub use places::{OutsideLinks, SharedPlaces};
pub use scan::{FilesRead, Library, LibraryFile, file_id, is_empty, is_out_of_reach};

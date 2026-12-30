//! The server's secret that library file ids are derived with, in `<data_dir>/library-key`.

use std::fs;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::error::ServerError;

pub const KEY_FILE: &str = "library-key";

/// File ids come from the path of a file on the server, which guests must not learn:
/// keyed with this, an id does not confirm a guess of that path.
#[derive(Clone, PartialEq, Eq)]
pub struct LibraryKey(pub(super) [u8; 32]);

impl std::fmt::Debug for LibraryKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LibraryKey(..)")
    }
}

impl LibraryKey {
    /// The key of `data_dir`, made on first start. A changed key changes every file id.
    pub fn load_or_create(data_dir: &Path) -> Result<LibraryKey, ServerError> {
        let path = data_dir.join(KEY_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => URL_SAFE_NO_PAD
                .decode(text.trim())
                .ok()
                .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
                .map(LibraryKey)
                .ok_or_else(|| ServerError::State(format!("{}: not a key", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let key = LibraryKey(rand::random());
                fs::create_dir_all(data_dir)?;
                let text = URL_SAFE_NO_PAD.encode(key.0);
                sppy_common::file::replace_private_synced(&path, text.as_bytes())?;
                Ok(key)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// A key for tests of the scan that do not go through a data folder.
    #[cfg(test)]
    pub(crate) fn fixed() -> LibraryKey {
        LibraryKey([7; 32])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_made_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let first = LibraryKey::load_or_create(dir.path()).unwrap();
        assert_eq!(LibraryKey::load_or_create(dir.path()).unwrap(), first);
        let other = tempfile::tempdir().unwrap();
        assert_ne!(LibraryKey::load_or_create(other.path()).unwrap(), first);
    }

    #[test]
    fn a_damaged_key_is_an_error_not_a_new_key() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(KEY_FILE), "nope").unwrap();
        assert!(LibraryKey::load_or_create(dir.path()).is_err());
    }
}

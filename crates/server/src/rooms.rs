//! Rooms besides the main one. The main room lives in the data directory itself (its
//! host link is the server's admin link: it changes the shared folders); every other
//! room has a directory of its own under `rooms/`, with its tokens and state. The owner
//! of the server adds and removes them (`sppy-server room …`); all share the library.

use std::path::{Path, PathBuf};

use crate::ServerError;
use crate::tokens::{self, Tokens};

/// The main room's name: taken.
pub const MAIN: &str = "main";
/// In the directory of a room no server has opened yet. A running one that finds it where it
/// has a room open knows that the room was removed and added again since it last looked.
const NEW_FILE: &str = "new";
const MAX_NAME_CHARS: usize = 32;

/// Where the other rooms live.
pub fn rooms_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("rooms")
}

/// The directory of the room `name` (the data directory itself for the main room).
pub fn room_dir(data_dir: &Path, name: &str) -> PathBuf {
    if name == MAIN { data_dir.to_path_buf() } else { rooms_dir(data_dir).join(name) }
}

/// Room names go into paths and links: letters, digits, `-` and `_`, up to 32.
pub fn check_name(name: &str) -> Result<(), ServerError> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME_CHARS
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && name != MAIN;
    if ok {
        Ok(())
    } else {
        Err(ServerError::Config(format!(
            "invalid room name {name:?}: use up to {MAX_NAME_CHARS} letters, digits, - and _ \
             (and not \"{MAIN}\")"
        )))
    }
}

/// Make a new room with its own tokens.
pub fn add(data_dir: &Path, name: &str) -> Result<Tokens, ServerError> {
    check_name(name)?;
    let dir = room_dir(data_dir, name);
    if dir.exists() {
        return Err(ServerError::Config(format!("room {name:?} already exists")));
    }
    std::fs::create_dir_all(&dir)?;
    // Before the tokens: with them the room is there for a server to see.
    std::fs::write(dir.join(NEW_FILE), "")?;
    Ok(tokens::load_or_create(&dir)?.0)
}

/// Whether the room in `dir` was added and no server has opened it since.
pub(crate) fn is_new(dir: &Path) -> bool {
    dir.join(NEW_FILE).is_file()
}

/// A server opens the room in `dir`. Whether [`is_new`] now tells of a later `add`: not if
/// the file could not be removed.
pub(crate) fn opened(dir: &Path) -> bool {
    match std::fs::remove_file(dir.join(NEW_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            tracing::warn!("cannot remove {}: {e}", dir.join(NEW_FILE).display());
            false
        }
        _ => true,
    }
}

/// Delete a room: its tokens (links stop working), playlist and position. A running
/// server notices within a moment and closes it.
pub fn remove(data_dir: &Path, name: &str) -> Result<(), ServerError> {
    check_name(name)?;
    let dir = room_dir(data_dir, name);
    if !dir.join(tokens::TOKENS_FILE).is_file() {
        return Err(ServerError::Config(format!("no room {name:?}")));
    }
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// The other rooms, by name.
pub fn list(data_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(rooms_dir(data_dir)) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().join(tokens::TOKENS_FILE).is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| check_name(n).is_ok())
        .collect();
    names.sort();
    names
}

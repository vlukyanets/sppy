//! `state.json` load/save (spec §4.8).

use std::fs;
use std::path::Path;

use sppy_common::file::replace_private_synced;

use crate::room::PersistedState;

const FILE_NAME: &str = "state.json";

/// Load the saved room. A file that cannot be read is renamed to `state.json.bad` (the next
/// save would write over it) and ignored.
pub fn load_state(data_dir: &Path) -> Option<PersistedState> {
    let path = data_dir.join(FILE_NAME);
    let read = match fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    read.inspect_err(|e| {
        let bad = data_dir.join("state.json.bad");
        tracing::warn!("cannot read {}: {e}; moved to {}", path.display(), bad.display());
        if let Err(e) = fs::rename(&path, &bad) {
            tracing::warn!("cannot rename it: {e}");
        }
    })
    .ok()
}

pub fn save_state(data_dir: &Path, state: &PersistedState) -> std::io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let json = serde_json::to_vec_pretty(state).expect("state always serializes");
    replace_private_synced(&data_dir.join(FILE_NAME), &json)
}

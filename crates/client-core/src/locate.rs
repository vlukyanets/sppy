//! Answers the machine's lookups on this machine's disk: a local copy found by
//! fingerprint, a complete cached copy, the subtitle files beside it.

use std::path::Path;
use std::sync::Mutex;

use sppy_client_machine::io::{LocateRequest, Located};

use crate::cache::MediaCache;
use crate::local_index::LocalIndex;

/// Reads files and may fingerprint them: run it off the client's loop.
pub(crate) fn locate(
    index: &Mutex<LocalIndex>,
    cache: &MediaCache,
    req: &LocateRequest,
    touch: bool,
) -> Located {
    let local = req.fingerprint.as_ref().and_then(|fp| index.lock().expect("local index").find(fp));
    let cached = req
        .file_id
        .as_ref()
        .and_then(|id| cache.complete_matching(id, req.fingerprint.as_ref()).map(|p| (id, p)))
        .map(|(id, p)| {
            if touch {
                cache.touch(id);
            }
            p
        });
    let subtitles_present = req.subtitle_paths.iter().map(|p| subtitle_present(p)).collect();
    Located { local, cached, subtitles_present }
}

/// A VobSub (`.idx`) counts only with its `.sub` beside it.
fn subtitle_present(path: &Path) -> bool {
    path.is_file()
        && (path.extension().is_none_or(|e| e != "idx") || path.with_extension("sub").is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sppy_proto::{FileId, Subtitle};

    #[test]
    fn cache_paths_match_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = MediaCache::new(dir.path().to_path_buf(), 1 << 30);
        let id = FileId("00000000000000ab".into());
        let subs = [Subtitle { index: 2, label: None, ext: "srt".into() }];
        let (path, sub_paths) =
            sppy_client_machine::cache_paths(dir.path(), &id, &subs).expect("plain names");
        assert_eq!(Some(path), cache.path_for(&id));
        assert_eq!(sub_paths, [dir.path().join("00000000000000ab.sub2.srt")]);
    }

    #[test]
    fn a_vobsub_counts_only_with_its_pair() {
        let dir = tempfile::tempdir().unwrap();
        let idx = dir.path().join("a.sub0.idx");
        std::fs::write(&idx, b"x").unwrap();
        assert!(!subtitle_present(&idx));
        std::fs::write(idx.with_extension("sub"), b"x").unwrap();
        assert!(subtitle_present(&idx));
        assert!(!subtitle_present(&dir.path().join("missing.srt")));
    }
}

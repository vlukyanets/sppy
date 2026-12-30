//! Index of "my media folders": finds a local copy of a server file by fingerprint,
//! whatever its name or folder (spec §7.2).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use sppy_common::media::{fingerprint, is_video};
use sppy_proto::Fingerprint;

const MAX_DEPTH: usize = 32;

/// Fingerprints already computed, keyed by path, size and mtime.
#[derive(Debug, Default)]
pub struct KnownFingerprints(HashMap<(PathBuf, u64, SystemTime), Fingerprint>);

#[derive(Debug, Default)]
pub struct LocalIndex {
    by_size: HashMap<u64, Vec<(PathBuf, SystemTime)>>,
    fp_cache: KnownFingerprints,
}

impl LocalIndex {
    /// Recursive scan (any depth, video extensions only, hidden entries skipped). Blocking.
    pub fn scan(roots: &[PathBuf]) -> LocalIndex {
        let mut idx = LocalIndex::default();
        let mut visited = std::collections::HashSet::new();
        for root in roots {
            idx.walk(root, 0, &mut visited);
        }
        idx
    }

    /// Hand the computed fingerprints over to a fresh scan (see [`Self::with_fingerprints`]).
    pub fn take_fingerprints(&mut self) -> KnownFingerprints {
        std::mem::take(&mut self.fp_cache)
    }

    /// Reuse fingerprints of files that did not change since they were computed.
    pub fn with_fingerprints(mut self, known: KnownFingerprints) -> Self {
        self.fp_cache = known;
        self
    }

    fn walk(&mut self, dir: &Path, depth: usize, visited: &mut std::collections::HashSet<PathBuf>) {
        // Symlinked directories may form loops: visit each real directory once.
        if !visited.insert(std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())) {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = e.path();
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            if meta.is_dir() {
                if depth < MAX_DEPTH {
                    self.walk(&path, depth + 1, visited);
                }
            } else if meta.is_file() && is_video(&path) {
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                self.by_size.entry(meta.len()).or_default().push((path, mtime));
            }
        }
    }

    pub fn len(&self) -> usize {
        self.by_size.values().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A local file with this fingerprint: same size first, then a hash comparison. Blocking, but
/// the index is free while files are read: their drive may not answer for long.
pub fn find(index: &Mutex<LocalIndex>, fp: &Fingerprint) -> Option<PathBuf> {
    find_with(index, fp, fingerprint)
}

fn find_with(
    index: &Mutex<LocalIndex>,
    fp: &Fingerprint,
    read: impl Fn(&Path) -> std::io::Result<Fingerprint>,
) -> Option<PathBuf> {
    let candidates = index.lock().expect("local index").by_size.get(&fp.size)?.clone();
    for (path, mtime) in candidates {
        // Gone, or another file by now.
        let as_scanned = |m: std::fs::Metadata| {
            m.len() == fp.size && m.modified().unwrap_or(SystemTime::UNIX_EPOCH) == mtime
        };
        if !std::fs::metadata(&path).is_ok_and(as_scanned) {
            continue;
        }
        let key = (path.clone(), fp.size, mtime);
        let known = index.lock().expect("local index").fp_cache.0.get(&key).cloned();
        let local = match known {
            Some(f) => f,
            None => match read(&path) {
                Ok(f) => {
                    index.lock().expect("local index").fp_cache.0.insert(key, f.clone());
                    f
                }
                Err(e) => {
                    tracing::debug!("cannot fingerprint {}: {e}", path.display());
                    continue;
                }
            },
        };
        if local == *fp {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;

    use sppy_common::media::fingerprint;

    use super::*;

    fn write(root: &Path, rel: &str, bytes: &[u8]) -> PathBuf {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, bytes).unwrap();
        p
    }

    fn scan(roots: &[PathBuf]) -> Mutex<LocalIndex> {
        Mutex::new(LocalIndex::scan(roots))
    }

    #[test]
    fn finds_file_regardless_of_layout() {
        let server = tempfile::tempdir().unwrap();
        let mine = tempfile::tempdir().unwrap();
        let original = write(server.path(), "Movie.mkv", b"the movie bytes");
        let copy = write(mine.path(), "deep/nested/whatever-name.bin.mkv", b"the movie bytes");
        let idx = scan(&[mine.path().to_path_buf()]);
        assert_eq!(find(&idx, &fingerprint(&original).unwrap()), Some(copy));
    }

    /// Its fingerprint is remembered, but it may have been deleted or replaced since.
    #[test]
    fn a_file_that_is_gone_or_another_one_now_is_not_found() {
        let mine = tempfile::tempdir().unwrap();
        let copy = write(mine.path(), "a.mkv", b"the movie bytes");
        let wanted = fingerprint(&copy).unwrap();
        let idx = scan(&[mine.path().to_path_buf()]);
        assert_eq!(find(&idx, &wanted), Some(copy.clone()));
        write(mine.path(), "a.mkv", b"other bytes");
        assert_eq!(find(&idx, &wanted), None);
        fs::remove_file(&copy).unwrap();
        assert_eq!(find(&idx, &wanted), None);
    }

    /// A drive may take long to answer, or never do: other lookups and a new scan go on.
    #[test]
    fn the_index_is_free_while_a_file_is_read() {
        let mine = tempfile::tempdir().unwrap();
        let copy = write(mine.path(), "a.mkv", b"the movie bytes");
        let wanted = fingerprint(&copy).unwrap();
        let index = Mutex::new(LocalIndex::scan(&[mine.path().to_path_buf()]));
        let read = |path: &Path| {
            assert!(index.try_lock().is_ok(), "held while {} is read", path.display());
            fingerprint(path)
        };
        assert_eq!(find_with(&index, &wanted, read), Some(copy.clone()));
        let again = |_: &Path| panic!("its fingerprint is known");
        assert_eq!(find_with(&index, &wanted, again), Some(copy));
    }

    #[test]
    fn same_size_different_content_not_matched() {
        let server = tempfile::tempdir().unwrap();
        let mine = tempfile::tempdir().unwrap();
        let original = write(server.path(), "a.mkv", b"aaaa");
        write(mine.path(), "b.mkv", b"bbbb");
        let idx = scan(&[mine.path().to_path_buf()]);
        assert_eq!(find(&idx, &fingerprint(&original).unwrap()), None);
    }

    #[test]
    fn ignores_non_video_extensions_and_hidden() {
        let server = tempfile::tempdir().unwrap();
        let mine = tempfile::tempdir().unwrap();
        let original = write(server.path(), "a.mkv", b"same");
        write(mine.path(), "a.txt", b"same");
        write(mine.path(), ".hidden/a.mkv", b"same");
        let idx = scan(&[mine.path().to_path_buf()]);
        assert_eq!(find(&idx, &fingerprint(&original).unwrap()), None);
        assert_eq!(idx.lock().unwrap().len(), 0);
    }

    #[test]
    fn several_roots_and_missing_root() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        write(a.path(), "x.mkv", b"1");
        let wanted = write(b.path(), "y.mp4", b"22");
        let idx =
            scan(&[a.path().to_path_buf(), "/nonexistent/sppy".into(), b.path().to_path_buf()]);
        assert_eq!(idx.lock().unwrap().len(), 2);
        assert_eq!(find(&idx, &fingerprint(&wanted).unwrap()), Some(wanted));
    }
}

#[cfg(all(test, unix))]
mod symlink_tests {
    use super::*;

    #[test]
    fn a_pipe_is_not_indexed() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("x.mkv");
        assert!(std::process::Command::new("mkfifo").arg(pipe).status().unwrap().success());
        assert!(LocalIndex::scan(&[dir.path().to_path_buf()]).is_empty());
    }

    #[test]
    fn symlink_loop_is_indexed_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("a/movie.mkv"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.path(), dir.path().join("a/loop")).unwrap();
        assert_eq!(LocalIndex::scan(&[dir.path().to_path_buf()]).len(), 1);
    }
}

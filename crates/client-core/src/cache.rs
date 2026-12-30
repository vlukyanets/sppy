//! Download cache with an LRU size limit (spec §7.1).
//!
//! Files: `<id>` (complete), `<id>.part` (in progress), `<id>.sub<N>.<ext>` (subtitles).
//! Everything starting with `<id>` belongs to one entry; recency is the newest mtime.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sppy_proto::{FileId, Fingerprint};

use crate::download::part_path;

#[derive(Debug, Clone)]
pub struct MediaCache {
    dir: PathBuf,
    limit_bytes: u64,
}

struct Entry {
    files: Vec<PathBuf>,
    size: u64,
    newest: SystemTime,
}

impl MediaCache {
    pub fn new(dir: PathBuf, limit_bytes: u64) -> Self {
        MediaCache { dir, limit_bytes }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the file goes; `None` for an id that is not a plain file name (the id comes
    /// from the server and must never lead outside the cache).
    pub fn path_for(&self, id: &FileId) -> Option<PathBuf> {
        id.is_well_formed().then(|| self.dir.join(&id.0))
    }

    /// The cached file, if fully downloaded.
    pub fn complete(&self, id: &FileId) -> Option<PathBuf> {
        let p = self.path_for(id)?;
        (p.is_file() && !part_path(&p).exists()).then_some(p)
    }

    /// The cached file, if fully downloaded and, when `fingerprint` is known, the file it
    /// describes. The id says only where the server keeps the file: one cached under it
    /// may hold what the file held before the host replaced it, or come from another
    /// server with a folder of the same name. Such a file is removed.
    pub fn complete_matching(
        &self,
        id: &FileId,
        fingerprint: Option<&Fingerprint>,
    ) -> Option<PathBuf> {
        let p = self.complete(id)?;
        let Some(want) = fingerprint else { return Some(p) };
        match sppy_common::media::fingerprint(&p) {
            Ok(got) if got == *want => Some(p),
            Ok(_) => {
                tracing::info!("the cached {} is not the server's file any more", id.0);
                let _ = std::fs::remove_file(&p);
                None
            }
            Err(_) => None,
        }
    }

    /// Mark an entry as just used.
    pub fn touch(&self, id: &FileId) {
        let Some(p) = self.path_for(id) else { return };
        if let Ok(f) = std::fs::File::options().write(true).open(&p)
            && let Err(e) = f.set_modified(SystemTime::now())
        {
            tracing::debug!("cannot touch {}: {e}", p.display());
        }
    }

    fn entries(&self) -> HashMap<String, Entry> {
        let mut out: HashMap<String, Entry> = HashMap::new();
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return out };
        for e in rd.flatten() {
            let Ok(meta) = e.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let id = name.split('.').next().unwrap_or_default().to_owned();
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let entry = out.entry(id).or_insert(Entry {
                files: Vec::new(),
                size: 0,
                newest: SystemTime::UNIX_EPOCH,
            });
            entry.files.push(e.path());
            entry.size += meta.len();
            entry.newest = entry.newest.max(mtime);
        }
        out
    }

    pub fn used_bytes(&self) -> u64 {
        self.entries().values().map(|e| e.size).sum()
    }

    /// Delete least recently used entries until under the limit. Returns bytes freed. What
    /// cannot be deleted (Windows: a player has it open) stays until the next time.
    pub fn evict(&self, protected: &HashSet<FileId>) -> u64 {
        self.evict_with(protected, |f| std::fs::remove_file(f))
    }

    fn evict_with(
        &self,
        protected: &HashSet<FileId>,
        remove: impl Fn(&Path) -> io::Result<()>,
    ) -> u64 {
        let entries = self.entries();
        let mut used: u64 = entries.values().map(|e| e.size).sum();
        let mut candidates: Vec<(&String, &Entry)> =
            entries.iter().filter(|(id, _)| !protected.contains(&FileId((*id).clone()))).collect();
        candidates.sort_by_key(|(_, e)| e.newest);
        let mut freed = 0;
        for (_, entry) in candidates {
            if used <= self.limit_bytes {
                break;
            }
            // The list is some time old: the room may have gone to this one meanwhile, or
            // its download gone on.
            if entry.files.iter().any(|f| modified(f).is_some_and(|t| t > entry.newest)) {
                continue;
            }
            // Another eviction may have been faster.
            let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
            let failed = entry.files.iter().find_map(|f| remove(f).err().filter(|e| !gone(e)));
            if let Some(e) = failed {
                tracing::warn!("cannot delete from the cache: {e}");
                continue;
            }
            used -= entry.size;
            freed += entry.size;
        }
        freed
    }

    /// Delete everything except protected entries. What cannot be deleted (Windows: a player
    /// has it open) does not keep the rest; the error is the first one met.
    pub fn clear(&self, protected: &HashSet<FileId>) -> io::Result<()> {
        self.clear_with(protected, |f| std::fs::remove_file(f))
    }

    fn clear_with(
        &self,
        protected: &HashSet<FileId>,
        remove: impl Fn(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut first_error = Ok(());
        for (id, entry) in self.entries() {
            if !protected.contains(&FileId(id)) {
                for f in &entry.files {
                    first_error = first_error.and(remove(f));
                }
            }
        }
        first_error
    }
}

fn modified(file: &Path) -> Option<SystemTime> {
    std::fs::metadata(file).and_then(|m| m.modified()).ok()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;

    fn put(dir: &Path, name: &str, size: usize, age_secs: u64) {
        let p = dir.join(name);
        std::fs::write(&p, vec![0u8; size]).unwrap();
        let t = SystemTime::now() - Duration::from_secs(age_secs);
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
    }

    fn ids(set: &[&str]) -> HashSet<FileId> {
        set.iter().map(|s| FileId((*s).into())).collect()
    }

    #[test]
    fn a_cached_file_counts_only_if_it_is_the_fingerprinted_one() {
        let dir = tempfile::tempdir().unwrap();
        let cache = MediaCache::new(dir.path().to_owned(), u64::MAX);
        let id = FileId("0123456789abcdef".into());
        let path = cache.path_for(&id).unwrap();
        std::fs::write(&path, b"the server's file").unwrap();
        let right = sppy_common::media::fingerprint(&path).unwrap();
        assert_eq!(cache.complete_matching(&id, Some(&right)), Some(path.clone()));
        assert_eq!(cache.complete_matching(&id, None), Some(path.clone()), "nothing to check");
        let other = Fingerprint { hash: "0".repeat(64), ..right };
        assert_eq!(cache.complete_matching(&id, Some(&other)), None);
        assert!(!path.exists(), "removed");
    }

    #[test]
    fn evicts_oldest_over_limit() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "old", 400, 300);
        put(dir.path(), "old.sub0.srt", 10, 300);
        put(dir.path(), "mid", 400, 200);
        put(dir.path(), "new", 400, 100);
        let c = MediaCache::new(dir.path().into(), 1000);
        assert_eq!(c.used_bytes(), 1210);
        let freed = c.evict(&ids(&[]));
        assert_eq!(freed, 410);
        assert!(!dir.path().join("old").exists());
        assert!(!dir.path().join("old.sub0.srt").exists(), "subtitles go with their video");
        assert!(dir.path().join("mid").exists());
        assert_eq!(c.used_bytes(), 800);
    }

    /// Two at once (a download is done, the next one starts): what the other has deleted
    /// already is gone, and nothing more recent has to go in its place.
    #[test]
    fn a_file_another_eviction_deleted_counts_as_gone() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "old", 600, 300);
        put(dir.path(), "mid", 600, 200);
        put(dir.path(), "new", 600, 100);
        let c = MediaCache::new(dir.path().into(), 1300);
        c.evict_with(&ids(&[]), |f| {
            std::fs::remove_file(f).unwrap();
            std::fs::remove_file(f)
        });
        assert!(!dir.path().join("old").exists());
        assert!(dir.path().join("mid").exists());
    }

    /// The room went to an item while others were being deleted: its copy is in use now.
    #[test]
    fn a_file_used_since_the_eviction_began_stays() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) = ("aaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbb", "cccccccccccccccc");
        put(dir.path(), a, 600, 300);
        put(dir.path(), b, 600, 200);
        put(dir.path(), c, 600, 100);
        let cache = MediaCache::new(dir.path().into(), 700);
        cache.evict_with(&ids(&[]), |f| {
            cache.touch(&FileId(b.into()));
            std::fs::remove_file(f)
        });
        assert!(dir.path().join(b).exists());
        assert!(!dir.path().join(a).exists());
        assert!(!dir.path().join(c).exists());
    }

    /// Windows does not delete what a player still has open: the item before, mostly.
    #[cfg(windows)]
    #[test]
    fn a_file_in_use_does_not_keep_the_others() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "open", 600, 300);
        put(dir.path(), "old", 600, 200);
        put(dir.path(), "new", 600, 100);
        let _open = std::fs::File::options()
            .read(true)
            .share_mode(0)
            .open(dir.path().join("open"))
            .unwrap();
        let c = MediaCache::new(dir.path().into(), 1300);
        c.evict(&ids(&[]));
        assert!(dir.path().join("open").exists());
        assert!(!dir.path().join("old").exists());
        assert!(dir.path().join("new").exists());
    }

    #[test]
    fn never_evicts_protected() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "old", 600, 300);
        put(dir.path(), "new", 600, 100);
        let c = MediaCache::new(dir.path().into(), 500);
        c.evict(&ids(&["old"]));
        assert!(dir.path().join("old").exists());
        assert!(!dir.path().join("new").exists());
    }

    #[test]
    fn parts_count_toward_usage() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "aaaaaaaaaaaaaaaa.part", 700, 300);
        put(dir.path(), "bbbbbbbbbbbbbbbb", 700, 100);
        let c = MediaCache::new(dir.path().into(), 1000);
        assert_eq!(c.used_bytes(), 1400);
        c.evict(&ids(&[]));
        assert!(!dir.path().join("aaaaaaaaaaaaaaaa.part").exists());
        assert!(c.complete(&FileId("bbbbbbbbbbbbbbbb".into())).is_some());
    }

    #[test]
    fn touch_makes_entry_recent() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "aaaaaaaaaaaaaaaa", 600, 300);
        put(dir.path(), "bbbbbbbbbbbbbbbb", 600, 100);
        let c = MediaCache::new(dir.path().into(), 700);
        c.touch(&FileId("aaaaaaaaaaaaaaaa".into()));
        c.evict(&ids(&[]));
        assert!(dir.path().join("aaaaaaaaaaaaaaaa").exists());
        assert!(!dir.path().join("bbbbbbbbbbbbbbbb").exists());
    }

    #[test]
    fn clear_keeps_protected() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "a", 10, 0);
        put(dir.path(), "b", 10, 0);
        put(dir.path(), "c.part", 10, 0);
        let c = MediaCache::new(dir.path().into(), u64::MAX);
        c.clear(&ids(&["b"])).unwrap();
        assert!(!dir.path().join("a").exists());
        assert!(dir.path().join("b").exists());
        assert!(!dir.path().join("c.part").exists());
    }

    /// One file that cannot be deleted does not keep the others.
    #[test]
    fn clearing_goes_on_past_a_file_that_stays() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c", "c.sub0.srt", "d"] {
            put(dir.path(), name, 10, 0);
        }
        let c = MediaCache::new(dir.path().into(), u64::MAX);
        for stuck in ["b", "c"] {
            put(dir.path(), stuck, 10, 0);
            let kept = c.clear_with(&ids(&["d"]), |f| {
                if f.ends_with(stuck) {
                    return Err(io::Error::other("in use"));
                }
                std::fs::remove_file(f)
            });
            assert_eq!(kept.unwrap_err().to_string(), "in use");
            let mut left: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            left.sort();
            assert_eq!(left, [stuck, "d"]);
        }
    }

    #[test]
    fn complete_requires_no_part() {
        let dir = tempfile::tempdir().unwrap();
        let (whole, unfinished) = ("00000000000000aa", "00000000000000bb");
        put(dir.path(), whole, 10, 0);
        put(dir.path(), unfinished, 10, 0);
        put(dir.path(), &format!("{unfinished}.part"), 10, 0);
        let c = MediaCache::new(dir.path().into(), u64::MAX);
        assert_eq!(c.complete(&FileId(whole.into())), Some(dir.path().join(whole)));
        assert_eq!(c.complete(&FileId(unfinished.into())), None);
        assert_eq!(c.complete(&FileId("00000000000000cc".into())), None, "not there");
    }

    #[test]
    fn missing_dir_is_empty() {
        let c = MediaCache::new("/nonexistent/sppy-cache".into(), 1);
        assert_eq!(c.used_bytes(), 0);
        assert_eq!(c.evict(&HashSet::new()), 0);
    }

    #[test]
    fn paths_are_never_built_from_malformed_ids() {
        let cache = MediaCache::new(PathBuf::from("/c/media"), 0);
        let good = FileId("0123456789abcdef".into());
        assert_eq!(cache.path_for(&good), Some(PathBuf::from("/c/media/0123456789abcdef")));
        for bad in ["../../.bashrc", "/etc/passwd", "x"] {
            assert_eq!(cache.path_for(&FileId(bad.into())), None, "{bad}");
            assert_eq!(cache.complete(&FileId(bad.into())), None, "{bad}");
        }
    }
}

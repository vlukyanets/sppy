//! Answers the machine's lookups on this machine's disk: a local copy found by
//! fingerprint, a complete cached copy, the subtitle files beside it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use sppy_client_machine::io::{LocateRequest, Located, Purpose};
use tokio::task::AbortHandle;
use tokio::time::{Instant, timeout_at};

use crate::cache::MediaCache;
use crate::local_index::{LocalIndex, find};

/// How long an item waits for the disks.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Patience {
    /// One that sleeps needs some seconds, a network drive that is gone may never answer.
    pub usual: Duration,
    /// For my folders while one of them still has not answered an earlier lookup: enough for
    /// those that work.
    pub overdue: Duration,
}

pub(crate) const PATIENCE: Patience =
    Patience { usual: Duration::from_secs(10), overdue: Duration::from_secs(1) };

/// The lookups under way: the newest one per purpose.
#[derive(Default)]
pub(crate) struct Lookups {
    current: Option<AbortHandle>,
    next: Option<AbortHandle>,
    /// Alive while a search of my folders that was given up still waits for its disk.
    overdue: Arc<Mutex<Weak<()>>>,
}

impl Lookups {
    /// Tells what `mine` (a copy in my folders) and `kept` (what the cache has) find, each a
    /// read of the disk. What does not answer in time counts as not found; should a copy in
    /// my folders turn up later, all of it is told once more.
    ///
    /// The lookup before is dropped: what it read of the cache may not be so any more, and
    /// this one looks everywhere again.
    pub fn start(
        &mut self,
        purpose: Purpose,
        mine: impl FnOnce() -> Option<PathBuf> + Send + 'static,
        kept: impl FnOnce() -> Located + Send + 'static,
        patience: Patience,
        tell: impl Fn(Located) + Send + 'static,
    ) {
        let started = tokio::spawn(locate(mine, kept, patience, self.overdue.clone(), tell));
        let before = match purpose {
            Purpose::Current => &mut self.current,
            Purpose::Next => &mut self.next,
        };
        let before = before.replace(started.abort_handle());
        before.inspect(AbortHandle::abort);
    }
}

async fn locate(
    mine: impl FnOnce() -> Option<PathBuf> + Send + 'static,
    kept: impl FnOnce() -> Located + Send + 'static,
    patience: Patience,
    overdue: Arc<Mutex<Weak<()>>>,
    tell: impl Fn(Located),
) {
    let asked = Instant::now();
    let until = asked + patience.usual;
    let still_overdue = overdue.lock().expect("overdue").upgrade().is_some();
    let mine_until = if still_overdue { asked + patience.overdue } else { until };
    let searching = Arc::new(());
    let search = Arc::downgrade(&searching);
    let mut mine = tokio::task::spawn_blocking(move || {
        let _searching = searching;
        mine()
    });
    let kept = timeout_at(until, tokio::task::spawn_blocking(kept)).await;
    let kept = kept.ok().and_then(Result::ok).unwrap_or_default();
    match timeout_at(mine_until, &mut mine).await {
        Ok(local) => tell(Located { local: local.unwrap_or_default(), ..kept }),
        Err(_) => {
            tracing::warn!("my media folders do not answer; going on without a local copy");
            if !still_overdue {
                *overdue.lock().expect("overdue") = search;
            }
            tell(kept.clone());
            if let Ok(Some(path)) = mine.await {
                tell(Located { local: Some(path), ..kept });
            }
        }
    }
}

/// A copy in my folders. Reads files and may fingerprint them.
pub(crate) fn in_my_folders(index: &Mutex<LocalIndex>, req: &LocateRequest) -> Option<PathBuf> {
    find(index, req.fingerprint.as_ref()?)
}

/// What the cache has of the item; `touch` marks it as just used.
pub(crate) fn in_the_cache(cache: &MediaCache, req: &LocateRequest, touch: bool) -> Located {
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
    Located { local: None, cached, subtitles_present }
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

    fn cached() -> Located {
        Located { cached: Some("/cache/a".into()), ..Located::default() }
    }

    const SHORT: Duration = Duration::from_millis(20);
    /// Longer than a test may take.
    const LONG: Duration = Duration::from_secs(3_600);
    const IMPATIENT: Patience = Patience { usual: SHORT, overdue: SHORT };

    type Told = tokio::sync::mpsc::UnboundedReceiver<Located>;

    fn start(
        lookups: &mut Lookups,
        mine: impl FnOnce() -> Option<PathBuf> + Send + 'static,
        kept: impl FnOnce() -> Located + Send + 'static,
        patience: Patience,
    ) -> Told {
        let (tx, told) = tokio::sync::mpsc::unbounded_channel();
        lookups.start(Purpose::Current, mine, kept, patience, move |found| {
            let _ = tx.send(found);
        });
        told
    }

    /// A folder on a drive that answers once told to.
    fn slow_folder() -> (std::sync::mpsc::Sender<()>, impl FnOnce() -> Option<PathBuf> + Send) {
        let (answer, disk) = std::sync::mpsc::channel::<()>();
        (answer, move || disk.recv().ok().map(|()| PathBuf::from("/nas/a.mkv")))
    }

    /// A network drive that is gone: the item opens without it, and a copy that turns up
    /// later is told of (it can still take the place of a download).
    #[tokio::test]
    async fn folders_that_do_not_answer_do_not_hold_the_item() {
        let (answer, mine) = slow_folder();
        let mut told = start(&mut Lookups::default(), mine, cached, IMPATIENT);
        assert_eq!(told.recv().await, Some(cached()));
        answer.send(()).unwrap();
        let late = Located { local: Some("/nas/a.mkv".into()), ..cached() };
        assert_eq!(told.recv().await, Some(late));
        assert_eq!(told.recv().await, None);
    }

    /// The same for the disk of the cache.
    #[tokio::test]
    async fn a_cache_that_does_not_answer_does_not_hold_the_lookup() {
        let (answer, disk) = std::sync::mpsc::channel::<()>();
        let kept = move || {
            let _ = disk.recv();
            cached()
        };
        let mut told = start(&mut Lookups::default(), || None, kept, IMPATIENT);
        assert_eq!(told.recv().await, Some(Located::default()));
        assert_eq!(told.recv().await, None, "nothing to add");
        drop(answer);
    }

    /// A download ended, or subtitles were fetched, after the lookup before had read the
    /// cache: what it tells late would start the download again.
    #[tokio::test]
    async fn only_the_newest_lookup_tells() {
        let mut lookups = Lookups::default();
        let (answer, mine) = slow_folder();
        let patient = Patience { usual: LONG, overdue: LONG };
        let mut before = start(&mut lookups, mine, Located::default, patient);
        let mut told = start(&mut lookups, || None, cached, patient);
        assert_eq!(told.recv().await, Some(cached()));
        // It may not even have asked its disk yet.
        let _ = answer.send(());
        assert_eq!(before.recv().await, None);
    }

    /// A drive that is gone is waited for once, not at every step of every item.
    #[tokio::test]
    async fn folders_that_still_do_not_answer_are_not_waited_for_as_long() {
        let mut lookups = Lookups::default();
        let (answer, mine) = slow_folder();
        let mut told = start(&mut lookups, mine, cached, IMPATIENT);
        assert_eq!(told.recv().await, Some(cached()));
        let (_never, mine) = slow_folder();
        let once_gone = Patience { usual: LONG, overdue: SHORT };
        let mut told = start(&mut lookups, mine, cached, once_gone);
        let soon = tokio::time::timeout(Duration::from_secs(10), told.recv()).await;
        assert_eq!(soon.expect("waited as long again"), Some(cached()));
        // Once it has answered, it is waited for as before.
        let gone = lookups.overdue.lock().unwrap().clone();
        assert!(gone.upgrade().is_some());
        answer.send(()).unwrap();
        while gone.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    }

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

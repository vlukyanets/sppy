//! Scanning shared folders of which one may not answer (see [`crate::looks`]): it is left
//! out after a while, and the others are scanned all the same.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sppy_common::config::MediaRoot;

use crate::library::{Avoid, FingerprintCache, Library, LibraryKey, OutsideLinks};
use crate::looks::Looks;

/// What a scan found.
#[derive(Debug)]
pub struct Scanned {
    pub library: Library,
    /// The folders that did not answer: `library` has none of their files.
    pub silent: Vec<PathBuf>,
}

/// Whether the files are read for what the cache does not know of them.
#[derive(Clone, Copy)]
pub enum Metadata<'a> {
    Known,
    /// They are, and the cache is saved with this now and then: reading a large library
    /// takes hours, and the server may be stopped meanwhile.
    Read(&'a dyn Fn(&FingerprintCache)),
}

const SAVE_EVERY: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct Scanner {
    pub looks: Looks,
    /// What threads are still busy with, though no scan waits for them any more: nothing is
    /// asked a second time before they are done.
    stuck: Arc<Mutex<HashSet<(PathBuf, Kind)>>>,
    /// Called when such a folder answers after all: a new scan would find its files.
    back: Arc<dyn Fn() + Send + Sync>,
    /// The folders it was called for since they were last scanned to the end: one that is
    /// too slow every time would be scanned again and again.
    retried: Arc<Mutex<HashSet<PathBuf>>>,
    /// What threads have read, also those no scan waited for any more.
    read: Arc<Mutex<FingerprintCache>>,
}

enum Said<T, N> {
    /// Still at it, and this is new.
    Working(N),
    Done(T),
}

/// What a folder is asked for. One whose files are still being read, which can take hours,
/// is looked at and walked through all the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Look,
    Read,
}

/// How many times as long as a look a walk or the reading of a file may take: on a slow
/// drive it needs more.
const WORK: u32 = 3;

/// Whether the thread or the scan was first to end.
#[derive(PartialEq)]
enum Outcome {
    Open,
    Done,
    GivenUp,
}

impl Scanner {
    pub fn new(back: impl Fn() + Send + Sync + 'static) -> Scanner {
        Scanner {
            looks: Looks::default(),
            stuck: Arc::default(),
            back: Arc::new(back),
            retried: Arc::default(),
            read: Arc::default(),
        }
    }

    /// Scan `roots` (blocking). It ends even if a folder does not answer, now or half way.
    pub fn scan(
        &self,
        key: &LibraryKey,
        roots: &[MediaRoot],
        links: OutsideLinks,
        cache: &mut FingerprintCache,
        metadata: Metadata,
    ) -> Scanned {
        cache.merge(std::mem::take(&mut *self.read.lock().expect("read")));
        // One path may be shared under several names.
        let mut paths = HashSet::new();
        let mut folders: Vec<&MediaRoot> =
            roots.iter().filter(|r| paths.insert(r.path.as_path())).collect();
        let mut silent: Vec<PathBuf> = Vec::new();
        // All at once: several that do not answer take no longer than one.
        std::thread::scope(|s| {
            let look =
                |path| self.ask(path, Kind::Look, 1, |path, _: &dyn Fn(())| path.is_dir(), |()| {});
            let asked: Vec<_> =
                folders.iter().map(|r| (&r.path, s.spawn(move || look(&r.path)))).collect();
            for (path, answer) in asked {
                if !answer.join().is_ok_and(|a| a.is_some()) {
                    silent.push(path.clone());
                }
            }
        });
        folders.retain(|r| !silent.contains(&r.path));
        // A link is followed only into the folders that answer.
        let among: Vec<MediaRoot> = folders.iter().map(|r| (*r).clone()).collect();
        let mut found = Vec::new();
        for root in folders {
            let (key, folder, among, avoid) =
                (key.clone(), root.clone(), among.clone(), silent.clone());
            let scanner = self.clone();
            let walk = move |_: &Path, working: &dyn Fn(())| {
                let answers = |path: &Path| {
                    let look = |path: &Path, _: &dyn Fn(())| path.exists();
                    scanner.ask(path, Kind::Look, 1, look, |()| {}).is_some()
                };
                let avoid = Avoid { silent: &avoid, answers: &answers };
                Library::scan_root(&key, &folder, &among, links, avoid, &|| working(()))
            };
            match self.ask(&root.path, Kind::Look, WORK, walk, |()| {}) {
                Some(files) => found.push((root, files)),
                None => silent.push(root.path.clone()),
            }
        }
        for path in &silent {
            tracing::warn!("media folder {} does not answer, leaving it out", path.display());
        }
        let mut library = Library::empty(roots, links);
        for (root, mut files) in found {
            let done = match metadata {
                Metadata::Known => true,
                Metadata::Read(save) => self.read(root, files.clone(), cache, save),
            };
            // The files are known, whatever became of reading them.
            files.fill_known_metadata(cache);
            library.add(files);
            if done {
                self.retried.lock().expect("retried").remove(&root.path);
            }
        }
        Scanned { library, silent }
    }

    /// Read what the cache does not know of `files`; whether it came to the end.
    fn read(
        &self,
        root: &MediaRoot,
        mut files: Library,
        cache: &mut FingerprintCache,
        save: &dyn Fn(&FingerprintCache),
    ) -> bool {
        let (mut known, all) = (cache.clone(), self.read.clone());
        let work = move |_: &Path, news: &dyn Fn(FingerprintCache)| {
            files.fill_metadata(&mut known, &|read| {
                all.lock().expect("read").merge(read.clone());
                news(read);
            });
        };
        let mut saved = Instant::now();
        let done = self.ask(&root.path, Kind::Read, WORK, work, |read| {
            cache.merge(read);
            if saved.elapsed() >= SAVE_EVERY {
                save(cache);
                saved = Instant::now();
            }
        });
        if done.is_none() {
            tracing::warn!("reading the files in {} takes too long", root.path.display());
        }
        done.is_some()
    }

    /// What `work` finds at `path`, on a thread of its own; `None` once it has said nothing
    /// for `looks` times as long as a look may take, and while an earlier thread is stuck
    /// there. What it says goes to `news`.
    fn ask<T: Send + 'static, N: Send + 'static>(
        &self,
        path: &Path,
        kind: Kind,
        looks: u32,
        work: impl FnOnce(&Path, &dyn Fn(N)) -> T + Send + 'static,
        mut news: impl FnMut(N),
    ) -> Option<T> {
        let wait = self.looks.wait(path) * looks;
        if !self.stuck.lock().expect("stuck").insert((path.to_owned(), kind)) {
            return None;
        }
        let (tx, rx) = channel();
        let outcome = Arc::new(Mutex::new(Outcome::Open));
        let (stuck, back, ended) = (self.stuck.clone(), self.back.clone(), outcome.clone());
        let retried = self.retried.clone();
        self.looks.at(path, move |path| {
            let working = |new| {
                let _ = tx.send(Said::Working(new));
            };
            let work = std::panic::AssertUnwindSafe(|| work(path, &working));
            let found = std::panic::catch_unwind(work);
            stuck.lock().expect("stuck").remove(&(path.to_owned(), kind));
            let mut ended = ended.lock().expect("outcome");
            if *ended == Outcome::GivenUp {
                drop(ended);
                // Not if the drive has only given an error at last.
                if path.is_dir() && retried.lock().expect("retried").insert(path.to_owned()) {
                    back();
                }
                return;
            }
            *ended = Outcome::Done;
            if let Ok(found) = found {
                let _ = tx.send(Said::Done(found));
            }
        });
        loop {
            match rx.recv_timeout(wait) {
                Ok(Said::Working(new)) => news(new),
                Ok(Said::Done(found)) => return Some(found),
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) => {
                    let mut ended = outcome.lock().expect("outcome");
                    if *ended == Outcome::Open {
                        *ended = Outcome::GivenUp;
                        return None;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender};

    use super::*;

    const IN_TIME: Duration = Duration::from_secs(10);

    fn root(name: &str, dir: &Path) -> MediaRoot {
        let path = dir.join(name);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join(format!("{name}.mkv")), name).unwrap();
        MediaRoot { name: name.into(), path }
    }

    fn scan(scanner: &Scanner, roots: &[MediaRoot]) -> Scanned {
        let mut cache = FingerprintCache::default();
        let read = Metadata::Read(&|_| {});
        scanner.scan(&LibraryKey::fixed(), roots, OutsideLinks::Followed, &mut cache, read)
    }

    fn titles(scanned: &Scanned) -> Vec<&str> {
        scanned.library.files().map(|f| f.title.as_str()).collect()
    }

    /// The `nth` time it is asked, the folder answers only to what is sent, or once the
    /// sender is dropped. Then: what is told when one is back.
    fn scanner(held: &Path, nth: &'static [usize]) -> (Scanner, Sender<()>, Receiver<()>) {
        let (back, told) = channel();
        let mut scanner = Scanner::new(move || {
            let _ = back.send(());
        });
        let (answer, answers) = channel::<()>();
        let answers = Mutex::new(answers);
        let asked = std::sync::atomic::AtomicUsize::new(0);
        scanner.looks.short = Some((held.to_owned(), Duration::from_millis(100)));
        let held = held.to_owned();
        scanner.looks.before = Some(Arc::new(move |path| {
            if path == held
                && nth.contains(&asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
            {
                let _ = answers.lock().unwrap().recv();
            }
        }));
        (scanner, answer, told)
    }

    #[test]
    fn a_folder_that_does_not_answer_is_left_out_until_it_does() {
        let dir = tempfile::tempdir().unwrap();
        let roots = ["gone", "good"].map(|name| root(name, dir.path()));
        let (mut scanner, answer, back) = scanner(&roots[0].path, &[0]);
        for _ in 0..2 {
            let scanned = scan(&scanner, &roots);
            assert_eq!(titles(&scanned), ["good"]);
            assert_eq!(scanned.silent, [roots[0].path.clone()]);
        }
        assert!(back.try_recv().is_err());
        drop(answer);
        back.recv_timeout(IN_TIME).expect("told that it is back");
        scanner.looks.short = None;
        let scanned = scan(&scanner, &roots);
        assert_eq!(titles(&scanned), ["gone", "good"]);
        assert!(scanned.silent.is_empty());
        assert!(scanned.library.files().all(|f| f.fingerprint.is_some()));
        assert!(back.try_recv().is_err(), "told once");
    }

    /// One that is too slow every time is not scanned again and again for that.
    #[test]
    fn a_folder_too_slow_again_is_not_told_of_again() {
        let dir = tempfile::tempdir().unwrap();
        let roots = [root("slow", dir.path())];
        let (scanner, answer, back) = scanner(&roots[0].path, &[0, 1]);
        assert_eq!(scan(&scanner, &roots).silent.len(), 1);
        answer.send(()).unwrap();
        back.recv_timeout(IN_TIME).expect("told the first time");
        assert_eq!(scan(&scanner, &roots).silent.len(), 1);
        answer.send(()).unwrap();
        // Its thread is gone when nothing holds what it would call.
        drop(scanner);
        assert_eq!(
            back.recv_timeout(IN_TIME),
            Err(RecvTimeoutError::Disconnected),
            "told a second time"
        );
    }

    /// Files are listed although reading them takes too long, and what is read of them
    /// later is not lost.
    #[test]
    fn files_too_slow_to_read_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let roots = [root("slow", dir.path())];
        // Looked at, walked through, then read.
        let (mut scanner, answer, back) = scanner(&roots[0].path, &[2]);
        let scanned = scan(&scanner, &roots);
        assert_eq!(titles(&scanned), ["slow"]);
        assert!(scanned.silent.is_empty());
        assert!(scanned.library.files().all(|f| f.fingerprint.is_none()));
        drop(answer);
        back.recv_timeout(IN_TIME).expect("told that it is back");
        assert_eq!(scanner.read.lock().unwrap().len(), 1);
        scanner.looks.short = None;
        let scanned = scan(&scanner, &roots);
        assert!(scanned.library.files().all(|f| f.fingerprint.is_some()));
    }

    /// Whoever followed the link would wait for the folder it leads into.
    #[cfg(unix)]
    #[test]
    fn a_link_into_a_folder_that_does_not_answer_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let [good, gone] = ["good", "gone"].map(|name| root(name, dir.path()));
        std::os::unix::fs::symlink(&gone.path, good.path.join("folder")).unwrap();
        let link = good.path.join("link.mkv");
        std::os::unix::fs::symlink("../gone/gone.mkv", link).unwrap();
        // A drive mounted inside a shared folder, and shared itself.
        let inside = root("inside", &good.path);
        for (held, others) in [(&gone, vec!["good", "inside"]), (&inside, vec!["gone", "good"])] {
            let (scanner, _answer, _back) = scanner(&held.path, &[0]);
            let scanned = scan(&scanner, &[good.clone(), held.clone()]);
            let mut found = titles(&scanned);
            found.retain(|t| *t != "link");
            found.sort();
            assert_eq!(found, others);
        }
    }

    /// The files behind the link were known: they stay, like those of the folder itself.
    #[cfg(unix)]
    #[test]
    fn known_files_behind_a_link_not_followed_stay() {
        let dir = tempfile::tempdir().unwrap();
        let roots = ["good", "gone"].map(|name| root(name, dir.path()));
        std::os::unix::fs::symlink(&roots[1].path, roots[0].path.join("folder")).unwrap();
        // Three times in the first scan: looked at, walked through, read.
        let (mut scanner, _answer, _back) = scanner(&roots[1].path, &[3]);
        let short = scanner.looks.short.take();
        let before = scan(&scanner, &roots);
        assert_eq!(titles(&before), ["gone", "good", "gone"]);
        scanner.looks.short = short;
        let mut after = scan(&scanner, &roots);
        assert_eq!(titles(&after), ["good"]);
        after.library.keep_files(&after.silent, &before.library);
        let mut kept = titles(&after);
        kept.sort();
        assert_eq!(kept, ["gone", "gone", "good"]);
    }

    /// The first reading of a large folder takes hours: new files show meanwhile.
    #[test]
    fn a_folder_still_being_read_is_scanned() {
        let dir = tempfile::tempdir().unwrap();
        let roots = [root("slow", dir.path())];
        let (scanner, _answer, _back) = scanner(&roots[0].path, &[2]);
        assert_eq!(titles(&scan(&scanner, &roots)), ["slow"]);
        std::fs::write(roots[0].path.join("new.mkv"), "new").unwrap();
        let scanned = scan(&scanner, &roots);
        assert_eq!(titles(&scanned), ["new", "slow"]);
        assert!(scanned.silent.is_empty());
    }

    /// The drive is mounted inside one shared folder, and a folder on it is shared too.
    #[test]
    fn a_dead_drive_around_a_shared_folder_is_passed_by() {
        let dir = tempfile::tempdir().unwrap();
        let good = root("good", dir.path());
        let drive = root("drive", &good.path);
        let films = root("films", &drive.path);
        let (mut scanner, _answer, _back) = scanner(Path::new("/none"), &[]);
        let (_answer, answers) = channel::<()>();
        let answers = Mutex::new(answers);
        scanner.looks.short = Some((drive.path.clone(), Duration::from_millis(100)));
        scanner.looks.before = Some(Arc::new(move |path| {
            if path.starts_with(&drive.path) {
                let _ = answers.lock().unwrap().recv();
            }
        }));
        let scanned = scan(&scanner, &[good, films.clone()]);
        assert_eq!(titles(&scanned), ["good"]);
        assert_eq!(scanned.silent, [films.path]);
    }

    #[test]
    fn a_folder_shared_under_two_names_has_its_files_once_in_each() {
        let dir = tempfile::tempdir().unwrap();
        let a = root("a", dir.path());
        let b = MediaRoot { name: "b".into(), ..a.clone() };
        let (scanner, _answer, _back) = scanner(Path::new("/none"), &[]);
        let scanned = scan(&scanner, &[a, b]);
        assert_eq!(titles(&scanned), ["a"]);
        assert_eq!(scanned.library.tree().len(), 2);
    }

    /// A large library takes long; that is no reason to give up on it.
    #[test]
    fn work_that_goes_on_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let (mut scanner, _answer, _back) = scanner(Path::new("/none"), &[]);
        scanner.looks.short = Some((dir.path().to_owned(), Duration::from_secs(3)));
        // Three seconds without a word would be too long; this takes more in all.
        let work = |_: &Path, working: &dyn Fn(())| {
            for _ in 0..8 {
                std::thread::sleep(Duration::from_millis(500));
                working(());
            }
        };
        assert_eq!(scanner.ask(dir.path(), Kind::Look, 1, work, |()| {}), Some(()));
    }

    #[test]
    fn a_scan_that_panics_blocks_no_later_one() {
        let dir = tempfile::tempdir().unwrap();
        let (scanner, _answer, _back) = scanner(Path::new("/none"), &[]);
        let panics = |_: &Path, _: &dyn Fn(())| -> u8 { panic!("a test") };
        assert_eq!(scanner.ask(dir.path(), Kind::Look, 1, panics, |()| {}), None);
        assert_eq!(scanner.ask(dir.path(), Kind::Look, 1, |_, _: &dyn Fn(())| 7, |()| {}), Some(7));
    }
}

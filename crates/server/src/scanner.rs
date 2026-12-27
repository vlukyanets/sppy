//! Scanning shared folders of which one may not answer (see [`crate::looks`]): it is left
//! out after a while, and the others are scanned all the same.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sppy_common::config::MediaRoot;

use crate::library::{
    FilesRead, FingerprintCache, Library, LibraryKey, OutsideLinks, is_out_of_reach,
};
use crate::looks::Looks;

/// What a scan found.
#[derive(Debug)]
pub struct Scanned {
    pub library: Library,
    /// The folders that did not answer or are not there: `library` has none of their files.
    pub silent: Vec<PathBuf>,
    /// The folders with nothing at all in them.
    pub empty: Vec<PathBuf>,
    /// All there is was seen, and read if that was asked for.
    pub complete: bool,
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
    /// What it was called for since that last answered in time: one that is too slow every
    /// time would be scanned again and again without a pause.
    retried: Arc<Mutex<HashSet<(PathBuf, Kind)>>>,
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
    /// A step on the way to what a folder or link in it leads to (see [`Ways`]).
    Step,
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
        let folders: Vec<&MediaRoot> =
            roots.iter().filter(|r| paths.insert(r.path.as_path())).collect();
        let ways = Ways { scanner: self.clone(), known: Arc::default() };
        let mut silent: Vec<PathBuf> = Vec::new();
        let mut answering = Vec::new();
        // All at once: several that do not answer take no longer than one.
        std::thread::scope(|s| {
            let look = |path: &Path| {
                let real = ways.end(path, &|| {});
                let there = |path: &Path, _: &dyn Fn(())| !is_out_of_reach(path);
                let there =
                    real.is_some() && self.ask(path, Kind::Look, 1, there, |()| {}) == Some(true);
                (real, there)
            };
            let asked: Vec<_> =
                folders.iter().map(|r| (*r, s.spawn(move || look(&r.path)))).collect();
            for (root, answer) in asked {
                match answer.join() {
                    Ok((Some(real), true)) => answering.push((root, real)),
                    Ok((real, _)) => {
                        ways.avoid(&root.path, real.as_deref());
                        silent.push(root.path.clone());
                    }
                    Err(_) => silent.push(root.path.clone()),
                }
            }
        });
        let mut found = Vec::new();
        for (root, real) in &answering {
            // A link is followed only into the folders that answer.
            let among: Vec<MediaRoot> = answering
                .iter()
                .filter(|(r, _)| !silent.contains(&r.path))
                .map(|(r, _)| (*r).clone())
                .collect();
            let (key, folder, start) = (key.clone(), (*root).clone(), real.clone());
            let on_the_way = ways.clone();
            let walk = move |_: &Path, working: &dyn Fn(())| {
                let working = || working(());
                let answers = |path: &Path| match path.strip_prefix(&folder.path) {
                    // Not by way of what is around the folder: that may not answer.
                    Ok(rest) => on_the_way.end_from(start.clone(), rest, &working).is_some(),
                    Err(_) => on_the_way.end(path, &working).is_some(),
                };
                Library::scan_root(&key, &folder, &among, links, &answers, &working)
            };
            match self.ask(&root.path, Kind::Look, WORK, walk, |()| {}) {
                Some(files) => {
                    self.answered(&root.path, Kind::Look);
                    found.push((*root, files));
                }
                None => {
                    // No link in the folders still to come may lead there.
                    ways.avoid(&root.path, Some(real));
                    silent.push(root.path.clone());
                }
            }
        }
        for path in &silent {
            tracing::warn!("media folder {} cannot be reached, leaving it out", path.display());
        }
        let mut library = Library::empty(roots, links);
        let mut complete = silent.is_empty();
        let mut empty = Vec::new();
        for (root, mut files) in found {
            if files.is_empty_folder {
                empty.push(root.path.clone());
            }
            let done = match metadata {
                Metadata::Known => Some(FilesRead::default()),
                Metadata::Read(save) => self.read(root, files.clone(), cache, save),
            };
            complete &= done.as_ref().is_some_and(|d| !d.missed) && files.is_complete();
            // The files are known, whatever became of reading them.
            files.fill_known_metadata(cache);
            library.add(files);
            if done.is_some() {
                self.answered(&root.path, Kind::Read);
            }
        }
        Scanned { library, silent, empty, complete }
    }

    /// Read what the cache does not know of `files`; `None` if it did not come to the end.
    fn read(
        &self,
        root: &MediaRoot,
        mut files: Library,
        cache: &mut FingerprintCache,
        save: &dyn Fn(&FingerprintCache),
    ) -> Option<FilesRead> {
        let (mut known, all) = (cache.clone(), self.read.clone());
        let work = move |_: &Path, news: &dyn Fn(FingerprintCache)| {
            files.fill_metadata(&mut known, &|read| {
                all.lock().expect("read").merge(read.clone());
                news(read);
            })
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
        done
    }

    /// `path` is in time again: should it be too slow once more, that is a new outage.
    fn answered(&self, path: &Path, kind: Kind) {
        self.retried.lock().expect("retried").remove(&(path.to_owned(), kind));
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
                let place = (path.to_owned(), kind);
                if path.exists() && retried.lock().expect("retried").insert(place) {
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

/// Where folders and links lead, found out step by step: a drive that does not answer is
/// noticed at the first step onto it, wherever it is, and nothing on it is asked after that.
#[derive(Clone)]
struct Ways {
    scanner: Scanner,
    /// What this scan has found at each step. Two threads that come to one ask once.
    known: Arc<Mutex<HashMap<PathBuf, Arc<OnceLock<Step>>>>>,
}

#[derive(Clone)]
enum Step {
    Link(PathBuf),
    /// A file, a folder, or nothing.
    End,
    Silent,
}

/// As many links as Linux follows; more are a loop.
const MAX_LINKS: usize = 40;

/// The parts of `path`, the last one first.
fn parts(path: &Path) -> Vec<PathBuf> {
    let part = |c: Component| match c {
        // Windows links name their targets like this: `\\?\D:\films` is `D:\films`.
        Component::Prefix(p) => match p.kind() {
            Prefix::VerbatimDisk(d) => PathBuf::from(format!("{}:", char::from(d))),
            Prefix::VerbatimUNC(server, share) => {
                let (server, share) = (server.to_string_lossy(), share.to_string_lossy());
                PathBuf::from(format!(r"\\{server}\{share}"))
            }
            _ => PathBuf::from(p.as_os_str()),
        },
        c => PathBuf::from(c.as_os_str()),
    };
    path.components().rev().map(part).collect()
}

impl Ways {
    /// Go no way over `path`, a shared folder, or over `real`, where it really is.
    fn avoid(&self, path: &Path, real: Option<&Path>) {
        let mut known = self.known.lock().expect("known");
        for path in std::iter::once(path).chain(real) {
            known.insert(path.to_owned(), Arc::new(Step::Silent.into()));
        }
    }

    /// Where `path` ends up, all links followed; `None` if something on the way does not
    /// answer. `working` is called for each step newly found out about.
    fn end(&self, path: &Path, working: &dyn Fn()) -> Option<PathBuf> {
        self.end_from(PathBuf::new(), path, working)
    }

    /// The same for `path` below the folder `at`, which is no link and answers.
    fn end_from(&self, mut at: PathBuf, path: &Path, working: &dyn Fn()) -> Option<PathBuf> {
        let mut left = parts(path);
        let mut links = 0;
        while let Some(part) = left.pop() {
            match part.components().next() {
                Some(Component::Normal(_)) => at.push(&part),
                Some(Component::ParentDir) => {
                    at.pop();
                    continue;
                }
                Some(Component::CurDir) | None => continue,
                Some(Component::RootDir | Component::Prefix(_)) => {
                    at.push(&part);
                    continue;
                }
            }
            match self.step(&at, working) {
                Step::Silent => return None,
                Step::Link(_) if links == MAX_LINKS => return Some(at),
                Step::Link(to) => {
                    links += 1;
                    at.pop();
                    left.extend(parts(&to));
                }
                Step::End => {}
            }
        }
        Some(at)
    }

    fn step(&self, path: &Path, working: &dyn Fn()) -> Step {
        let known = self.known.lock().expect("known").entry(path.to_owned()).or_default().clone();
        let ask = || {
            let step =
                self.scanner.ask(path, Kind::Step, 1, |path, _: &dyn Fn(())| look(path), |()| {});
            working();
            match step {
                Some(step) => {
                    self.scanner.answered(path, Kind::Step);
                    step
                }
                None => {
                    tracing::warn!("{} does not answer, leaving it out", path.display());
                    Step::Silent
                }
            }
        };
        known.get_or_init(ask).clone()
    }
}

/// What is at `path`, asked of the drive itself (blocking).
fn look(path: &Path) -> Step {
    // Of a folder, `read_link` says that it is no link without asking its drive.
    let Ok(meta) = std::fs::symlink_metadata(path) else { return Step::End };
    if meta.is_symlink() {
        return std::fs::read_link(path).map_or(Step::End, Step::Link);
    }
    if meta.is_dir() {
        // The rest may still be known from before the drive went away, and one mounted on
        // demand is asked for only now.
        let _ = std::fs::read_dir(path).map(|mut entries| entries.next());
    }
    Step::End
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

    #[cfg(target_os = "linux")]
    #[test]
    fn a_scan_that_could_not_read_a_film_is_not_complete() {
        let dir = tempfile::tempdir().unwrap();
        let films = root("films", dir.path());
        // Reading its first bytes is an I/O error.
        std::os::unix::fs::symlink("/proc/self/mem", films.path.join("bad.mkv")).unwrap();
        let found = scan(&Scanner::new(|| {}), &[films]);
        assert_eq!(titles(&found), ["bad", "films"]);
        assert!(!found.complete, "it is read again");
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
        // Looked at, on the way, walked through, then read.
        let (mut scanner, answer, back) = scanner(&roots[0].path, &[3]);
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
        // Four times in the first scan: looked at, on the way of the link, walked through, read.
        let (mut scanner, _answer, _back) = scanner(&roots[1].path, &[4]);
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
        let (scanner, _answer, _back) = scanner(&roots[0].path, &[3]);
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

    /// A scanner to which nothing below `drive` answers, and what it has asked there.
    #[cfg(unix)]
    fn dead(drive: &Path) -> (Scanner, Sender<()>, Arc<Mutex<Vec<PathBuf>>>) {
        let (mut scanner, _, _) = scanner(Path::new("/none"), &[]);
        let (answer, answers) = channel::<()>();
        let (answers, asked) = (Mutex::new(answers), Arc::new(Mutex::new(Vec::new())));
        scanner.looks.short = Some((drive.to_owned(), Duration::from_millis(100)));
        let (drive, all) = (drive.to_owned(), asked.clone());
        scanner.looks.before = Some(Arc::new(move |path| {
            if path.starts_with(&drive) {
                all.lock().unwrap().push(path.to_owned());
                let _ = answers.lock().unwrap().recv();
            }
        }));
        (scanner, answer, asked)
    }

    /// Links lead to a drive that is not shared itself, or it is mounted in the folder.
    #[cfg(unix)]
    #[test]
    fn a_dead_drive_costs_only_what_is_on_it() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let good = root("good", dir.path());
        for around in [dir.path(), &good.path] {
            let drive = root("drive", around).path;
            std::fs::create_dir(drive.join("more")).unwrap();
            for i in 0..5 {
                let _ = std::fs::remove_file(good.path.join(format!("link{i}.mkv")));
                let film = ["drive.mkv", "more/none.mkv"][i % 2];
                symlink(drive.join(film), good.path.join(format!("link{i}.mkv"))).unwrap();
            }
            let _ = std::fs::remove_file(good.path.join("folder"));
            symlink(&drive, good.path.join("folder")).unwrap();
            let (scanner, _answer, asked) = dead(&drive);
            let scanned = scan(&scanner, std::slice::from_ref(&good));
            assert_eq!(titles(&scanned), ["good"]);
            assert!(scanned.silent.is_empty());
            assert_eq!(*asked.lock().unwrap(), [drive], "waited for once");
        }
    }

    /// What lay behind the link stays in the library, and is looked for when the drive is
    /// back.
    #[cfg(unix)]
    #[test]
    fn a_dead_drive_behind_a_link_is_told_of_when_it_is_back() {
        let dir = tempfile::tempdir().unwrap();
        let [good, drive] = ["good", "drive"].map(|name| root(name, dir.path()));
        std::os::unix::fs::symlink(&drive.path, good.path.join("folder")).unwrap();
        let roots = [good];
        let before = scan(&scanner(Path::new("/none"), &[]).0, &roots);
        assert_eq!(titles(&before), ["drive", "good"]);
        let (scanner, answer, back) = scanner(&drive.path, &[0]);
        let mut scanned = scan(&scanner, &roots);
        assert_eq!(titles(&scanned), ["good"]);
        assert!(!scanned.complete, "or its files would be forgotten");
        scanned.library.keep_files(&scanned.silent, &before.library);
        assert_eq!(titles(&scanned), ["good", "drive"]);
        drop(answer);
        back.recv_timeout(IN_TIME).expect("told that it is back");
    }

    /// A folder shared through a link is known by its real path too, and `..` in a link
    /// starts from where the link really is.
    #[cfg(unix)]
    #[test]
    fn a_dead_drive_is_known_by_any_path() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let real = root("real", dir.path());
        let drive = root("drive", dir.path());
        let films = root("films", &drive.path);
        std::fs::create_dir(dir.path().join("links")).unwrap();
        let shared = |name: &str, to: &Path| {
            let path = dir.path().join("links").join(name);
            symlink(to, &path).unwrap();
            MediaRoot { name: name.into(), path }
        };
        let roots = [shared("good", &real.path), shared("gone", &films.path)];
        symlink(&films.path, real.path.join("direct")).unwrap();
        symlink("../drive/films", real.path.join("up")).unwrap();
        let (mut scanner, _answer, _asked) = dead(&drive.path);
        // The look at the shared folder waits like one at the drive.
        let (before, gone) = (scanner.looks.before.take().unwrap(), roots[1].path.clone());
        let on_drive = films.path.clone();
        scanner.looks.before =
            Some(Arc::new(move |path| before(if path == gone { &on_drive } else { path })));
        let scanned = scan(&scanner, &roots);
        assert_eq!(titles(&scanned), ["real"]);
        assert_eq!(scanned.silent, [roots[1].path.clone()]);
    }

    /// A drive that fails, or was pulled out, has not lost its files.
    #[test]
    fn known_files_of_a_folder_that_is_not_there_stay() {
        let dir = tempfile::tempdir().unwrap();
        let roots = ["good", "gone"].map(|name| root(name, dir.path()));
        let (scanner, _answer, _back) = scanner(Path::new("/none"), &[]);
        let before = scan(&scanner, &roots);
        std::fs::rename(&roots[1].path, dir.path().join("elsewhere")).unwrap();
        let mut after = scan(&scanner, &roots);
        after.library.keep_files(&after.silent, &before.library);
        assert_eq!(titles(&after), ["good", "gone"]);
        // A film deleted from a folder that is there is gone.
        std::fs::remove_file(roots[0].path.join("good.mkv")).unwrap();
        let mut last = scan(&scanner, &roots);
        last.library.keep_files(&last.silent, &after.library);
        assert_eq!(titles(&last), ["gone"]);
    }

    /// Only a file or folder that is not there is gone; any other error may pass.
    #[cfg(unix)]
    #[test]
    fn known_files_that_give_an_error_stay() {
        let dir = tempfile::tempdir().unwrap();
        let roots = [root("films", dir.path())];
        let (scanner, _answer, _back) = scanner(Path::new("/none"), &[]);
        let before = scan(&scanner, &roots);
        let film = roots[0].path.join("films.mkv");
        std::fs::remove_file(&film).unwrap();
        // The error easiest to have: a name too long.
        std::os::unix::fs::symlink("x".repeat(300), &film).unwrap();
        let mut after = scan(&scanner, &roots);
        assert!(titles(&after).is_empty());
        after.library.keep_files(&after.silent, &before.library);
        assert_eq!(titles(&after), ["films"]);
    }

    #[cfg(windows)]
    #[test]
    fn a_verbatim_path_is_an_ordinary_one() {
        let whole = |path: &str| parts(Path::new(path)).iter().rev().collect::<PathBuf>();
        assert_eq!(whole(r"\\?\D:\films\a"), Path::new(r"D:\films\a"));
        assert_eq!(whole(r"\\?\UNC\nas\films\a"), Path::new(r"\\nas\films\a"));
    }

    /// A folder within one that did not answer may answer all the same.
    #[test]
    fn a_shared_folder_inside_a_silent_one_is_scanned_whole() {
        let dir = tempfile::tempdir().unwrap();
        let films = root("films", dir.path());
        let kids = root("kids", &films.path);
        root("deep", &kids.path);
        // On the way, looked at, then walked through.
        let (scanner, _answer, _back) = scanner(&films.path, &[2]);
        let scanned = scan(&scanner, &[films.clone(), kids]);
        assert_eq!(scanned.silent, [films.path]);
        assert_eq!(titles(&scanned), ["deep", "kids"]);
    }

    /// The folder is shared through a link, and another link names its real path.
    #[cfg(unix)]
    #[test]
    fn known_files_behind_a_link_past_a_shared_one_stay() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let [good, real] = ["good", "real"].map(|name| root(name, dir.path()));
        let shared = MediaRoot { name: "shared".into(), path: dir.path().join("shared") };
        symlink(&real.path, &shared.path).unwrap();
        symlink(&real.path, good.path.join("folder")).unwrap();
        let roots = [good, shared.clone()];
        let scan = |scanner: &Scanner| {
            let (key, mut cache) = (LibraryKey::fixed(), FingerprintCache::default());
            scanner.scan(&key, &roots, OutsideLinks::LeftOut, &mut cache, Metadata::Known)
        };
        let before = scan(&scanner(Path::new("/none"), &[]).0);
        assert_eq!(titles(&before), ["real", "good", "real"]);
        // On the way, then looked at.
        let (scanner, _answer, _back) = scanner(&shared.path, &[1]);
        let mut after = scan(&scanner);
        assert_eq!(after.silent, [shared.path]);
        after.library.keep_files(&after.silent, &before.library);
        assert_eq!(titles(&after).len(), 3);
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

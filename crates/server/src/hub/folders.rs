//! The shared folders as a pure state machine: which there are and whether they answer, the
//! changes the host asks for, and when to scan. No I/O, no clock, no threads: what happens
//! comes in as an [`Event`], what is to be done goes out as [`Effect`]s, carried out by
//! [`super::work`] and the hub.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::Duration;

use sppy_common::config::MediaRoot;
use sppy_proto::{ErrorCode, FolderAdding, MediaFolder, MediaFolderProblem, ReqId, ServerMsg};

use super::Seat;
use crate::looks::Seen;

/// Before a scan that missed something is made again.
const RESCAN_PAUSE: Duration = Duration::from_secs(60);

/// The pause after `rescans` that did not help: longer and longer, as what is missed may be
/// away for good.
fn rescan_pause(first: Duration, rescans: u32) -> Duration {
    first * 2u32.pow(rescans.min(6))
}

/// Which folders of this machine the host may add over the protocol.
#[derive(Debug, Clone, PartialEq)]
pub enum Adding {
    Anywhere,
    Within(PathBuf),
    NoMediaRoot,
}

/// Who asked for a change, to be told if it is refused.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Asker {
    pub seat: Seat,
    pub req_id: ReqId,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Add(NewFolder),
    Remove { name: String },
}

/// A folder the host asked to add.
#[derive(Debug, Clone, PartialEq)]
pub struct NewFolder {
    pub path: PathBuf,
    pub name: Option<String>,
}

/// A look at a folder to add, and what it is judged by.
#[derive(Debug, PartialEq)]
pub struct Check {
    pub asker: Asker,
    pub wanted: NewFolder,
    /// The folders shared now: it must not be one of them.
    pub among: Vec<MediaRoot>,
    /// Where those really are, as far as that is known. They are not looked at: one that does
    /// not answer would keep all others from being added.
    pub real: HashMap<PathBuf, PathBuf>,
    pub adding: Adding,
}

/// A change of the folders on its way into the config file.
#[derive(Debug, PartialEq)]
pub struct Save {
    pub asker: Asker,
    pub change: Change,
    pub before: Vec<MediaRoot>,
    pub after: Vec<MediaRoot>,
}

pub enum Event {
    /// See which folders are there: the server starts, or a host has joined.
    Look,
    /// Scan them all: the server starts, or the host asked for it.
    Rescan,
    /// The embedding app replaced the shared folders.
    Set(Vec<MediaRoot>),
    /// The main room's host asked for this. They may be gone when its turn comes: it is what
    /// they wanted all the same.
    Asked { asker: Asker, change: Change },
    /// A folder to add was looked at.
    Checked { check: Check, found: Result<(MediaRoot, Seen), MediaFolderProblem> },
    /// The config file has not been written in time; it still may be.
    SaveSilent,
    /// A change is in the config file, or could not be saved there.
    Saved { save: Save, result: Result<(), MediaFolderProblem> },
    /// A shared folder being looked at has not answered in time; it still may.
    Silent { path: PathBuf },
    /// The look at a shared folder is over; `None` if it failed.
    Looked { path: PathBuf, seen: Option<Seen> },
    /// A folder a scan had left out answers after all.
    Back,
    /// There is something in a shared folder that was empty, or there was a while ago and it
    /// may still be being filled.
    Filled,
    /// The pause after a scan that missed something is over.
    RescanDue,
    /// A scan ended; `None` if it failed, or was not the one waited for
    /// ([`SharedFolders::expects`]).
    Scanned(Option<Found>),
}

/// What a scan says of the folders.
pub struct Found {
    /// It has not seen all there is: something does not answer, or is not there.
    pub missed: bool,
    /// The folders with nothing at all in them.
    pub empty: Vec<PathBuf>,
    /// The files are not those of the scan before.
    pub changed: bool,
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    /// Look at a shared folder: answered by `Looked`, after a `Silent` if it takes long.
    Look(PathBuf),
    /// Answered by `Checked`.
    Check(Check),
    /// Answered by `Saved`, after a `SaveSilent` if it takes long.
    Save(Save),
    Deny {
        asker: Asker,
        code: ErrorCode,
    },
    /// Tell the hosts of the folders ([`SharedFolders::message`]).
    Tell,
    /// Only the files in [`SharedFolders::roots`] are shared from now on, under the names
    /// given there.
    KeepShared,
    /// Answered by `Scanned`.
    Scan {
        generation: u64,
        roots: Vec<MediaRoot>,
    },
    /// Then comes `RescanDue`.
    RescanAfter(Duration),
    /// Look into these folders at every such pause, and into no others any more, until there
    /// is something in one: `Filled`.
    WatchEmpty {
        folders: Vec<PathBuf>,
        every: Duration,
    },
    /// Then comes `Filled`; `None`: not any more.
    FilledAfter(Option<Duration>),
}

/// What the change being made waits for.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Making {
    /// Nothing is being changed.
    None,
    /// A look at the folder to add.
    Look,
    /// The config file.
    File(Asker),
    /// The config file too, but its disk does not answer: whoever asked was refused, and so
    /// is every change until it does. Two writers at once could undo each other's change.
    SilentFile,
}

pub struct SharedFolders {
    roots: Vec<MediaRoot>,
    /// The host may change them over the protocol.
    editable: bool,
    adding: Adding,
    /// What the last looks found; a folder not looked at yet is taken to be there.
    pub(super) seen: HashMap<PathBuf, Seen>,
    /// The folders being looked at, and whether to look once more after that. One that does
    /// not answer holds one thread, not one more each time it is asked for.
    pub(super) looking: HashMap<PathBuf, bool>,
    making: Making,
    /// The changes asked for meanwhile: they are made in the order asked.
    changes: VecDeque<(Asker, Change)>,
    /// The scan whose result counts.
    generation: u64,
    /// A scan runs. Another one waits for it: at once they would hash the same files again
    /// and write the fingerprint cache through the same temporary file.
    pub(super) scanning: bool,
    /// A scan was asked for while one ran: it starts when that one ends.
    scan_wanted: bool,
    /// The last scan has not seen all there is.
    missed: bool,
    /// How many scans in a row were made for that.
    rescans: u32,
    /// The pause before the next of them goes on.
    pub(super) rescan_waits: bool,
    /// The first pause.
    pub(super) pause: Duration,
    /// A shared folder that was empty is being filled.
    pub(super) filling: bool,
    out: Vec<Effect>,
}

impl SharedFolders {
    pub fn new(roots: Vec<MediaRoot>, editable: bool, adding: Adding) -> SharedFolders {
        SharedFolders {
            roots,
            editable,
            adding,
            seen: HashMap::new(),
            looking: HashMap::new(),
            making: Making::None,
            changes: VecDeque::new(),
            generation: 0,
            scanning: false,
            scan_wanted: false,
            missed: false,
            rescans: 0,
            rescan_waits: false,
            pause: RESCAN_PAUSE,
            filling: false,
            out: Vec::new(),
        }
    }

    pub fn roots(&self) -> &[MediaRoot] {
        &self.roots
    }

    /// Whether the result of this scan is good: the folders have not changed since it was
    /// asked for.
    pub fn expects(&self, generation: u64) -> bool {
        generation == self.generation
    }

    /// The folders as the hosts are told of them.
    pub fn message(&self) -> ServerMsg {
        let folder = |r: &MediaRoot| MediaFolder {
            name: r.name.clone(),
            path: r.path.to_string_lossy().into_owned(),
            available: self.seen.get(&r.path).is_none_or(|s| s.there),
        };
        let adding = match &self.adding {
            Adding::Anywhere => FolderAdding::Anywhere,
            Adding::Within(root) => {
                FolderAdding::Within { root: root.to_string_lossy().into_owned() }
            }
            Adding::NoMediaRoot => FolderAdding::NoMediaRoot,
        };
        let folders = self.roots.iter().map(folder).collect();
        ServerMsg::MediaFolders { folders, editable: self.editable, adding }
    }

    pub fn handle(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Look => self.look_at_all(),
            Event::Rescan => self.scan_anew(),
            Event::Set(roots) => self.set(roots),
            Event::Asked { asker, change } => {
                self.changes.push_back((asker, change));
                self.make_changes();
            }
            Event::Checked { check, found } => self.checked(check, found),
            Event::SaveSilent => {
                if let Making::File(asker) = self.making {
                    self.making = Making::SilentFile;
                    self.refuse(asker, MediaFolderProblem::CannotSave);
                    self.make_changes();
                }
            }
            Event::Saved { save, result } => self.saved(save, result),
            Event::Silent { path } => self.folder_seen(path, None),
            Event::Looked { path, seen } => {
                let again = self.looking.remove(&path) == Some(true);
                if again && self.roots.iter().any(|r| r.path == path) {
                    self.look(path.clone());
                }
                self.folder_seen(path, seen);
            }
            Event::Back => {
                self.scan_again();
                self.look_at_all();
            }
            Event::Filled => {
                self.filling = true;
                self.scan_again();
                self.look_at_all();
            }
            Event::RescanDue => {
                self.rescan_waits = false;
                // Something else may have brought a scan meanwhile that saw all.
                if self.missed {
                    self.rescans += 1;
                    self.scan_again();
                    self.look_at_all();
                }
            }
            Event::Scanned(found) => self.scanned(found),
        }
        std::mem::take(&mut self.out)
    }

    /// Scan, whatever a scan running now finds: that is out of date. One more starts after it,
    /// however many were asked for meanwhile.
    fn scan_anew(&mut self) {
        self.generation += 1;
        self.scan_again();
    }

    /// One more scan of the same folders. What a scan running now finds is still good.
    fn scan_again(&mut self) {
        if self.scanning {
            self.scan_wanted = true;
        } else {
            self.start_scan();
        }
    }

    fn start_scan(&mut self) {
        self.scanning = true;
        self.out.push(Effect::Scan { generation: self.generation, roots: self.roots.clone() });
    }

    fn scanned(&mut self, found: Option<Found>) {
        self.scanning = false;
        if std::mem::take(&mut self.scan_wanted) {
            self.start_scan();
        }
        let Some(Found { missed, empty, changed }) = found else { return };
        self.rescan_later(missed);
        // The place where a drive is mounted is an empty folder until it is. Only the empty
        // ones are looked into, so it costs next to nothing and the pause need not grow.
        self.out.push(Effect::WatchEmpty { folders: empty, every: self.pause });
        // Films may still be being copied into a folder that was empty: it is scanned until a
        // scan finds what the one before it did.
        self.filling &= changed;
        self.out.push(Effect::FilledAfter(self.filling.then_some(self.pause)));
    }

    /// What a scan missed may be back without anyone noticing, so it is made again after a
    /// pause.
    fn rescan_later(&mut self, missed: bool) {
        self.missed = missed;
        if !missed {
            self.rescans = 0;
        } else if !std::mem::replace(&mut self.rescan_waits, true) {
            self.out.push(Effect::RescanAfter(rescan_pause(self.pause, self.rescans)));
        }
    }

    /// See which folders are there; the answers come back one by one.
    fn look_at_all(&mut self) {
        let paths: HashSet<_> = self.roots.iter().map(|r| r.path.clone()).collect();
        self.seen.retain(|path, _| paths.contains(path) || self.looking.contains_key(path));
        for path in paths {
            match self.looking.get_mut(&path) {
                Some(again) => *again = true,
                None => self.look(path),
            }
        }
    }

    fn look(&mut self, path: PathBuf) {
        self.looking.insert(path.clone(), false);
        self.out.push(Effect::Look(path));
    }

    /// `None`: it does not answer, or the look failed.
    fn folder_seen(&mut self, path: PathBuf, seen: Option<Seen>) {
        let before = self.message();
        let last = self.seen.remove(&path);
        // The scans since it went have not seen its files.
        if seen.as_ref().is_some_and(|s| s.there) && last.as_ref().is_some_and(|s| !s.there) {
            self.scan_again();
        }
        let seen = seen.unwrap_or(Seen { there: false, real: last.and_then(|s| s.real) });
        self.seen.insert(path, seen);
        if self.message() != before {
            self.out.push(Effect::Tell);
        }
    }

    /// Make the changes asked for, up to one that has to wait.
    fn make_changes(&mut self) {
        while matches!(self.making, Making::None | Making::SilentFile)
            && let Some((asker, change)) = self.changes.pop_front()
        {
            let refused = match self.making {
                _ if !self.editable => Some(MediaFolderProblem::ChangesDisabled),
                Making::SilentFile => Some(MediaFolderProblem::CannotSave),
                _ => None,
            };
            if let Some(problem) = refused {
                self.refuse(asker, problem);
                continue;
            }
            match change {
                Change::Add(wanted) => self.check(asker, wanted),
                Change::Remove { name } => {
                    let mut roots = self.roots.clone();
                    roots.retain(|r| r.name != name);
                    let change = Change::Remove { name };
                    if roots.len() == self.roots.len() {
                        self.refuse(asker, MediaFolderProblem::UnknownFolder);
                    } else {
                        self.save(asker, change, roots);
                    }
                }
            }
        }
    }

    fn refuse(&mut self, asker: Asker, problem: MediaFolderProblem) {
        self.out.push(Effect::Deny { asker, code: ErrorCode::MediaFolder { problem } });
    }

    /// See whether the folder may be added.
    fn check(&mut self, asker: Asker, wanted: NewFolder) {
        self.making = Making::Look;
        let real = self.seen.iter().filter_map(|(p, s)| Some((p.clone(), s.real.clone()?)));
        self.out.push(Effect::Check(Check {
            asker,
            wanted,
            among: self.roots.clone(),
            real: real.collect(),
            adding: self.adding.clone(),
        }));
    }

    fn checked(&mut self, check: Check, found: Result<(MediaRoot, Seen), MediaFolderProblem>) {
        let Check { asker, wanted, among, .. } = check;
        // The embedding app has set others meanwhile.
        if among != self.roots {
            self.check(asker, wanted);
            return;
        }
        self.making = Making::None;
        match found {
            Err(problem) => self.refuse(asker, problem),
            Ok((root, seen)) => {
                self.seen.insert(root.path.clone(), seen);
                let mut roots = among;
                roots.push(root);
                self.save(asker, Change::Add(wanted), roots);
            }
        }
        self.make_changes();
    }

    /// Have the new list saved first, then use it.
    fn save(&mut self, asker: Asker, change: Change, after: Vec<MediaRoot>) {
        self.making = Making::File(asker);
        self.out.push(Effect::Save(Save { asker, change, before: self.roots.clone(), after }));
    }

    fn saved(&mut self, save: Save, result: Result<(), MediaFolderProblem>) {
        let told = std::mem::replace(&mut self.making, Making::None) == Making::SilentFile;
        match result {
            // The embedding app has set others meanwhile: made anew, on top of those.
            Ok(()) if save.before != self.roots => {
                self.changes.push_front((save.asker, save.change));
            }
            // Also one refused because it took so long: what is in the file is what is shared.
            Ok(()) => self.set(save.after),
            Err(problem) if !told => self.refuse(save.asker, problem),
            Err(_) => {}
        }
        self.make_changes();
    }

    fn set(&mut self, roots: Vec<MediaRoot>) {
        self.roots = roots;
        // The folders first: the scan tells of the library again only if it finds it changed.
        self.out.push(Effect::Tell);
        // Before the scan, which can take minutes: a folder no longer shared is not served
        // meanwhile, and one renamed shows its new name. The scans running now are out of
        // date, their results dropped.
        self.out.push(Effect::KeepShared);
        self.scan_anew();
        self.look_at_all();
    }
}

#[cfg(test)]
mod tests {
    use sppy_proto::ParticipantId;

    use super::*;

    fn root(name: &str) -> MediaRoot {
        MediaRoot { name: name.into(), path: format!("/{name}").into() }
    }

    fn sharing(names: &[&str]) -> SharedFolders {
        SharedFolders::new(names.iter().map(|n| root(n)).collect(), true, Adding::Anywhere)
    }

    fn asker(req_id: ReqId) -> Asker {
        Asker { seat: Seat { room: 0, pid: ParticipantId(1), conn: 1 }, req_id }
    }

    fn told(f: &mut SharedFolders, event: Event) -> Vec<Effect> {
        f.handle(event)
    }

    fn ask(f: &mut SharedFolders, req_id: ReqId, change: Change) -> Vec<Effect> {
        told(f, Event::Asked { asker: asker(req_id), change })
    }

    fn add(name: &str) -> Change {
        Change::Add(NewFolder { path: root(name).path, name: None })
    }

    fn remove(name: &str) -> Change {
        Change::Remove { name: name.into() }
    }

    fn there() -> Seen {
        Seen { there: true, real: None }
    }

    fn checked(check: Check) -> Event {
        let path = check.wanted.path.clone();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        Event::Checked { check, found: Ok((MediaRoot { name, path }, there())) }
    }

    fn the_check(effects: Vec<Effect>) -> Check {
        let mut checks = effects.into_iter().filter_map(|e| match e {
            Effect::Check(check) => Some(check),
            _ => None,
        });
        checks.next().expect("a check")
    }

    fn the_save(effects: Vec<Effect>) -> Save {
        let mut saves = effects.into_iter().filter_map(|e| match e {
            Effect::Save(save) => Some(save),
            _ => None,
        });
        saves.next().expect("a save")
    }

    fn scans(effects: &[Effect]) -> usize {
        effects.iter().filter(|e| matches!(e, Effect::Scan { .. })).count()
    }

    fn problem(req_id: ReqId, problem: MediaFolderProblem) -> Effect {
        Effect::Deny { asker: asker(req_id), code: ErrorCode::MediaFolder { problem } }
    }

    /// The disk with the config file has gone. Whoever asks is told, and once it is back
    /// what was written is what is shared.
    #[test]
    fn a_config_file_that_does_not_answer_refuses_changes_until_it_does() {
        for result in [Ok(()), Err(MediaFolderProblem::CannotSave)] {
            let mut f = sharing(&["a", "b"]);
            let save = the_save(ask(&mut f, 1, remove("a")));
            assert_eq!(ask(&mut f, 2, remove("b")), []);
            let full = MediaFolderProblem::CannotSave;
            assert_eq!(told(&mut f, Event::SaveSilent), [problem(1, full), problem(2, full)]);
            assert_eq!(ask(&mut f, 3, add("c")), [problem(3, full)], "nothing beside it");
            let written = result.is_ok();
            let effects = told(&mut f, Event::Saved { save, result });
            assert!(!effects.iter().any(|e| matches!(e, Effect::Deny { .. })), "told already");
            assert_eq!(effects.contains(&Effect::Tell), written);
            assert_eq!(f.roots().len(), if written { 1 } else { 2 });
            the_save(ask(&mut f, 4, remove("b")));
        }
    }

    #[test]
    fn a_change_saved_when_the_others_changed_is_made_on_top_of_them() {
        let mut f = sharing(&["a", "b"]);
        let save = the_save(ask(&mut f, 1, remove("a")));
        told(&mut f, Event::Set(vec![root("a"), root("c")]));
        let save = the_save(told(&mut f, Event::Saved { save, result: Ok(()) }));
        assert_eq!(save.after, [root("c")]);
    }

    fn found(missed: bool, changed: bool) -> Event {
        Event::Scanned(Some(Found { missed, empty: vec![], changed }))
    }

    #[test]
    fn a_change_waits_for_the_one_before_it() {
        let mut f = sharing(&[]);
        let check = the_check(ask(&mut f, 1, add("a")));
        assert_eq!(ask(&mut f, 2, remove("a")), []);
        let save = the_save(told(&mut f, checked(check)));
        assert_eq!(save.after, [root("a")]);
        assert_eq!(f.roots(), [], "not before it is saved");
        let save = the_save(told(&mut f, Event::Saved { save, result: Ok(()) }));
        assert_eq!((save.before, save.after), (vec![root("a")], vec![]));
    }

    /// Also when the one before it is refused.
    #[test]
    fn a_change_refused_makes_way_for_the_next() {
        let mut f = sharing(&["a"]);
        let check = the_check(ask(&mut f, 1, add("b")));
        ask(&mut f, 2, remove("x"));
        ask(&mut f, 3, remove("a"));
        let gone = MediaFolderProblem::NotFound;
        let effects = told(&mut f, Event::Checked { check, found: Err(gone) });
        let unknown = MediaFolderProblem::UnknownFolder;
        assert_eq!(effects[..2], [problem(1, gone), problem(2, unknown)]);
        let save = the_save(effects);
        let full = MediaFolderProblem::CannotSave;
        let effects = told(&mut f, Event::Saved { save, result: Err(full) });
        assert_eq!(effects, [problem(3, full)]);
        assert_eq!(f.roots(), [root("a")], "nothing changed");
    }

    /// The new folder must not be one of those shared by then.
    #[test]
    fn a_folder_is_checked_anew_when_the_others_changed() {
        let mut f = sharing(&["a"]);
        let check = the_check(ask(&mut f, 1, add("c")));
        told(&mut f, Event::Set(vec![root("b")]));
        let again = the_check(told(&mut f, checked(check)));
        assert_eq!(again.among, [root("b")]);
        assert_eq!(the_save(told(&mut f, checked(again))).after, [root("b"), root("c")]);
    }

    #[test]
    fn scans_run_one_at_a_time_and_only_the_last_counts() {
        let mut f = sharing(&["a"]);
        assert_eq!(scans(&told(&mut f, Event::Rescan)), 1);
        let first = f.generation;
        assert_eq!(scans(&told(&mut f, Event::Rescan)), 0);
        assert_eq!(scans(&told(&mut f, Event::Set(vec![root("b")]))), 0);
        assert!(!f.expects(first));
        let effects = told(&mut f, Event::Scanned(None));
        let generation = f.generation;
        assert_eq!(effects, [Effect::Scan { generation, roots: vec![root("b")] }]);
        assert_eq!(scans(&told(&mut f, found(false, true))), 0);
    }

    #[test]
    fn what_was_missed_is_scanned_for_until_it_is_found() {
        let mut f = sharing(&["a"]);
        told(&mut f, Event::Rescan);
        for rescans in 0..3 {
            let effects = told(&mut f, found(true, false));
            assert!(effects.contains(&Effect::RescanAfter(rescan_pause(RESCAN_PAUSE, rescans))));
            assert_eq!(scans(&told(&mut f, Event::RescanDue)), 1);
        }
        told(&mut f, found(true, false));
        // Another scan has found it before the pause was over.
        told(&mut f, Event::Rescan);
        told(&mut f, found(false, true));
        assert_eq!(told(&mut f, Event::RescanDue), []);
    }

    #[test]
    fn a_folder_that_does_not_answer_is_looked_at_by_one_look() {
        let mut f = sharing(&["a"]);
        let path = root("a").path;
        assert_eq!(told(&mut f, Event::Look), [Effect::Look(path.clone())]);
        assert_eq!(told(&mut f, Event::Look), []);
        assert_eq!(told(&mut f, Event::Silent { path: path.clone() }), [Effect::Tell]);
        assert_eq!(told(&mut f, Event::Look), []);
        let effects = told(&mut f, Event::Looked { path: path.clone(), seen: Some(there()) });
        assert!(effects.contains(&Effect::Look(path)), "once more, as asked meanwhile");
        assert_eq!(scans(&effects), 1, "the scans until now have not seen its files");
        assert!(effects.contains(&Effect::Tell));
    }

    #[test]
    fn the_pauses_before_rescans_grow_to_about_an_hour() {
        let minutes = [0, 1, 2, 6, 7, 1000].map(|n| rescan_pause(RESCAN_PAUSE, n).as_secs() / 60);
        assert_eq!(minutes, [1, 2, 4, 64, 64, 64]);
    }
}

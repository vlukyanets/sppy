//! What the shared folders need done ([`super::folders`]) on the disk and with time: looks,
//! scans, pauses. None of it holds up the hub's task; what comes of it goes back there.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sppy_common::config::MediaRoot;
use sppy_common::folders;
use sppy_proto::MediaFolderProblem;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

use super::HubInput;
use super::folders::{Adding, Check, Event, Save};
use crate::library::{FingerprintCache, LibraryKey, OutsideLinks, is_empty};
use crate::looks::{Looks, Seen};
use crate::scanner::{Metadata, Scanned, Scanner};

/// How the folders are scanned, and where what is known of them is kept.
pub struct Settings {
    /// The fingerprint cache lives here.
    pub data_dir: PathBuf,
    /// What becomes of links that lead out of the folders.
    pub links: OutsideLinks,
    /// What the ids of their files are derived with.
    pub key: LibraryKey,
    /// Where changes made by the host are saved; without it they last until the server stops.
    pub config_file: Option<PathBuf>,
    /// Tests: wait this long before hashing.
    pub hash_delay: Duration,
}

pub struct Work {
    pub settings: Settings,
    pub scanner: Scanner,
    /// The shared folders are looked at apart from the rooms: one that does not answer must
    /// not stop them.
    pub looks: Looks,
    /// Looks now and then into the shared folders the last scan found empty.
    empty: JoinSet<()>,
    filling: JoinSet<()>,
    /// The config file being written.
    saving: Option<JoinHandle<()>>,
    pub(super) hub: mpsc::UnboundedSender<HubInput>,
}

/// A full scan, files read included (blocking). What was read is kept for the next one.
fn scan(
    scanner: &Scanner,
    key: &LibraryKey,
    roots: &[MediaRoot],
    links: OutsideLinks,
    data_dir: &Path,
) -> Scanned {
    let save = |cache: &FingerprintCache| {
        if let Err(e) = cache.save(data_dir) {
            tracing::warn!("cannot save fingerprint cache: {e}");
        }
    };
    let mut cache = FingerprintCache::load(data_dir);
    let before = cache.clone();
    let scanned = scanner.scan(key, roots, links, &mut cache, Metadata::Read(&save));
    // The files on a drive that does not answer are not gone.
    if scanned.complete {
        cache.forget_absent(scanned.library.files().map(|f| f.abs_path.as_path()));
    }
    if cache != before {
        save(&cache);
    }
    scanned
}

impl Work {
    pub fn new(settings: Settings, scanner: Scanner, hub: mpsc::UnboundedSender<HubInput>) -> Work {
        Work {
            settings,
            scanner,
            looks: Looks::default(),
            empty: JoinSet::new(),
            filling: JoinSet::new(),
            saving: None,
            hub,
        }
    }

    /// Hash fingerprints / rescan in the background; the result comes back as
    /// `LibraryUpdated`.
    pub fn scan(&self, generation: u64, roots: Vec<MediaRoot>) {
        let Settings { data_dir, links, key, hash_delay, .. } = &self.settings;
        let (data_dir, links, key) = (data_dir.clone(), *links, key.clone());
        let (delay, scanner, hub) = (*hash_delay, self.scanner.clone(), self.hub.clone());
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let scan =
                tokio::task::spawn_blocking(move || scan(&scanner, &key, &roots, links, &data_dir));
            let scanned =
                scan.await.inspect_err(|e| tracing::error!("library scan failed: {e}")).ok();
            let _ = hub.send(HubInput::LibraryUpdated { generation, scanned });
        });
    }

    pub fn rescan_after(&self, pause: Duration) {
        let hub = self.hub.clone();
        tokio::spawn(async move {
            tokio::time::sleep(pause).await;
            let _ = hub.send(HubInput::Folders(Event::RescanDue));
        });
    }

    pub fn watch_empty(&mut self, folders: Vec<PathBuf>, every: Duration) {
        // Ends the looks until now.
        self.empty = JoinSet::new();
        for path in folders {
            let (looks, hub) = (self.looks.clone(), self.hub.clone());
            self.empty.spawn(async move {
                loop {
                    tokio::time::sleep(every).await;
                    if !matches!(looks.at(&path, is_empty).await, Ok(true)) {
                        break;
                    }
                }
                let _ = hub.send(HubInput::Folders(Event::Filled));
            });
        }
    }

    pub fn filled_after(&mut self, pause: Option<Duration>) {
        // Ends a pause begun before.
        self.filling = JoinSet::new();
        if let Some(pause) = pause {
            let hub = self.hub.clone();
            self.filling.spawn(async move {
                tokio::time::sleep(pause).await;
                let _ = hub.send(HubInput::Folders(Event::Filled));
            });
        }
    }

    pub fn look(&self, path: PathBuf) {
        let mut look = self.looks.at(&path, Seen::at);
        let wait = self.looks.wait(&path);
        let hub = self.hub.clone();
        tokio::spawn(async move {
            let seen = match tokio::time::timeout(wait, &mut look).await {
                Ok(seen) => seen,
                Err(_) => {
                    let _ = hub.send(HubInput::Folders(Event::Silent { path: path.clone() }));
                    look.await
                }
            };
            let _ = hub.send(HubInput::Folders(Event::Looked { path, seen: seen.ok() }));
        });
    }

    pub fn check(&self, check: Check) {
        let Check { wanted, among, real, adding, .. } = &check;
        let (name, among) = (wanted.name.clone(), among.clone());
        let (real, adding) = (real.clone(), adding.clone());
        let look = self.looks.at(&wanted.path, move |path| {
            match &adding {
                Adding::Anywhere => {}
                Adding::Within(root) => folders::check_within(path, root)?,
                Adding::NoMediaRoot => return Err(MediaFolderProblem::NoMediaRoot),
            }
            let real = |p: &Path| real.get(p).cloned().unwrap_or_else(|| p.to_owned());
            let root = folders::new_folder_beside(&among, path, name.as_deref(), real)?;
            Ok((root, Seen::at(path)))
        });
        let wait = self.looks.wait(&wanted.path);
        let hub = self.hub.clone();
        tokio::spawn(async move {
            let found = match tokio::time::timeout(wait, look).await {
                Ok(Ok(found)) => found,
                _ => {
                    let path = check.wanted.path.display();
                    tracing::warn!("cannot add {path}: it does not answer");
                    Err(MediaFolderProblem::NotFound)
                }
            };
            let _ = hub.send(HubInput::Folders(Event::Checked { check, found }));
        });
    }

    /// Put the change into the config file, if there is one.
    pub fn save(&mut self, save: Save) {
        let hub = self.hub.clone();
        let Some(file) = self.settings.config_file.clone() else {
            let _ = hub.send(HubInput::Folders(Event::Saved { save, result: Ok(()) }));
            return;
        };
        let (before, after) = (save.before.clone(), save.after.clone());
        let mut write =
            self.looks.at(&file, move |file| folders::change_media_in_file(file, &before, &after));
        let wait = self.looks.wait(&file);
        self.saving = Some(tokio::spawn(async move {
            let written = match tokio::time::timeout(wait, &mut write).await {
                Ok(written) => written,
                Err(_) => {
                    tracing::error!("{} does not answer: folders not saved", file.display());
                    let _ = hub.send(HubInput::Folders(Event::SaveSilent));
                    write.await
                }
            };
            let failed = |e: &dyn std::fmt::Display| {
                tracing::error!("cannot change the folders in {}: {e}", file.display());
            };
            let result = match written {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => {
                    failed(&e);
                    Err(match e {
                        folders::ChangeError::NameTaken => MediaFolderProblem::NameTaken,
                        _ => MediaFolderProblem::CannotSave,
                    })
                }
                Err(e) => {
                    failed(&e);
                    Err(MediaFolderProblem::CannotSave)
                }
            };
            let _ = hub.send(HubInput::Folders(Event::Saved { save, result }));
        }));
    }

    /// Wait for the config file, unless its disk does not answer; whether it was written.
    pub async fn finish(&mut self) -> bool {
        let (Some(saving), Some(file)) = (self.saving.take(), &self.settings.config_file) else {
            return false;
        };
        let ended = tokio::time::timeout(self.looks.wait(file), saving).await.is_ok();
        if !ended {
            tracing::error!("{} does not answer: not waited for any more", file.display());
        }
        ended
    }
}

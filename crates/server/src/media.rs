//! State shared between the room hub and the HTTP media routes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::RwLock;

use sppy_proto::ParticipantId;
use tokio::sync::watch;

use crate::disks::Disks;
use crate::library::{Library, SharedPlaces};

/// A participant of one of the rooms: the room's index in the hub and their id there.
type Who = (usize, ParticipantId);

/// The session tokens accepted on `/media`. A participant's tokens (a comeback brings a new
/// one) share a sender, dropped with the last of them: whatever is being sent to them ends.
#[derive(Default)]
pub struct Sessions(HashMap<String, (Who, watch::Sender<()>)>);

impl Sessions {
    /// Make `current` the tokens accepted.
    pub fn replace<'a>(&mut self, current: impl Iterator<Item = (&'a str, Who)>) {
        let mut present: HashMap<Who, watch::Sender<()>> =
            self.0.drain().map(|(_, session)| session).collect();
        self.0 = current
            .map(|(token, who)| {
                let here = present.entry(who).or_insert_with(|| watch::Sender::new(()));
                (token.to_owned(), (who, here.clone()))
            })
            .collect();
    }

    /// Whether `token` is accepted: then a receiver that closes when its participant is
    /// no longer in the room.
    pub fn get(&self, token: &str) -> Option<watch::Receiver<()>> {
        self.0.get(token).map(|(_, here)| here.subscribe())
    }
}

#[derive(Default)]
pub struct SharedMedia {
    pub library: RwLock<Library>,
    /// Session tokens accepted on `/media` (kept in sync by the hub).
    pub sessions: RwLock<Sessions>,
    /// What the library's files are read with.
    pub disks: Disks,
}

impl SharedMedia {
    /// See [`Sessions::get`].
    pub fn session(&self, token: &str) -> Option<watch::Receiver<()>> {
        self.sessions.read().expect("sessions lock").get(token)
    }

    /// Path of a library file, one of its subtitles, or a VobSub subtitle's `.sub` companion,
    /// and where such a file may be opened: ask that first, it may have changed since the scan.
    pub fn resolve(
        &self,
        file_id: &str,
        subtitle: Option<u32>,
        companion: bool,
    ) -> Option<(PathBuf, SharedPlaces)> {
        let lib = self.library.read().expect("library lock");
        let f = lib.get(&sppy_proto::FileId(file_id.to_owned()))?;
        let path = match (subtitle, companion) {
            (None, _) => Some(f.abs_path.clone()),
            (Some(i), false) => {
                f.subtitles.iter().find(|(s, _)| s.index == i).map(|(_, p)| p.clone())
            }
            (Some(i), true) => f.subtitle_companions.get(&i).cloned(),
        }?;
        Some((path, lib.shared_places().clone()))
    }
}

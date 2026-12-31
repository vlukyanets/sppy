//! State shared between the room hub and the HTTP media routes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use sppy_proto::ParticipantId;
use tokio::sync::{Semaphore, watch};

use crate::disks::Disks;
use crate::library::{Library, SharedPlaces};
use crate::listing::Listing;

/// Downloads one participant may have at once: each takes a connection and an open file, and
/// a process may have only so many (1024 by default). A player needs a few: the film, its
/// subtitles, the next film fetched ahead.
pub const MAX_DOWNLOADS: usize = 32;

/// A participant of one of the rooms: the room's index in the hub and their id there.
type Who = (usize, ParticipantId);

/// What a participant's tokens (a comeback brings a new one) have in common.
#[derive(Clone)]
struct Present {
    /// Dropped with the last of the tokens: their downloads end.
    here: watch::Sender<()>,
    /// See [`MAX_DOWNLOADS`].
    downloads: Arc<Semaphore>,
}

/// What a valid token gives.
pub struct Session {
    /// Closes when the participant is no longer in the room.
    pub present: watch::Receiver<()>,
    /// One for each download under way.
    pub downloads: Arc<Semaphore>,
}

/// The session tokens accepted on `/media` and `/library`.
#[derive(Default)]
pub struct Sessions(HashMap<String, (Who, Present)>);

impl Sessions {
    /// Make `current` the tokens accepted.
    pub fn replace<'a>(&mut self, current: impl Iterator<Item = (&'a str, Who)>) {
        let mut present: HashMap<Who, Present> =
            self.0.drain().map(|(_, session)| session).collect();
        self.0 = current
            .map(|(token, who)| {
                let present = present.entry(who).or_insert_with(|| Present {
                    here: watch::Sender::new(()),
                    downloads: Arc::new(Semaphore::new(MAX_DOWNLOADS)),
                });
                (token.to_owned(), (who, present.clone()))
            })
            .collect();
    }

    /// `None`: `token` is not accepted.
    pub fn get(&self, token: &str) -> Option<Session> {
        self.0
            .get(token)
            .map(|(_, p)| Session { present: p.here.subscribe(), downloads: p.downloads.clone() })
    }
}

#[derive(Default)]
pub struct SharedMedia {
    pub library: RwLock<Library>,
    /// The library as the rooms were last told of it; `None`: nobody was yet.
    pub listing: RwLock<Option<Arc<Listing>>>,
    /// Session tokens accepted on `/media` and `/library` (kept in sync by the hub).
    pub sessions: RwLock<Sessions>,
    /// What the library's files are read with.
    pub disks: Disks,
}

impl SharedMedia {
    /// See [`Sessions::get`].
    pub fn session(&self, token: &str) -> Option<Session> {
        self.sessions.read().expect("sessions lock").get(token)
    }

    pub fn listing(&self) -> Option<Arc<Listing>> {
        self.listing.read().expect("listing lock").clone()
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

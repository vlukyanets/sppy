//! What the room is told about my item, fetching the next one ahead, keeping the cache.

use std::collections::HashSet;
use std::mem::discriminant;

use sppy_player_types::PlayerEvent;
use sppy_proto::{ClientMsg, FileId, ItemId, MediaStatus, Source};

use crate::ClientMachine;
use crate::api::UiEvent;
use crate::io::{Effect, Located, Priority, Purpose};
use crate::item::{Media, Phase};

/// The reserve a streamed item needs before it counts as ready, when the room has no
/// setting for it.
const DEFAULT_RESERVE_MS: u64 = 10_000;

impl ClientMachine {
    /// The media the player has, loaded or still loading.
    pub(crate) fn media_mut(&mut self) -> Option<&mut Media> {
        match &mut self.items.current.as_mut()?.phase {
            Phase::Loading(m) | Phase::Loaded(m) => Some(m),
            _ => None,
        }
    }

    pub(crate) fn loaded_media(&self) -> Option<&Media> {
        match &self.items.current.as_ref()?.phase {
            Phase::Loaded(m) => Some(m),
            _ => None,
        }
    }

    /// Tell the room a new status, if it is new.
    fn change_status(&mut self, status: MediaStatus) {
        if self.items.current.as_ref().is_some_and(|c| c.status != status) {
            self.set_status(status);
        }
    }

    /// Events about the file itself: opened, buffering, cache, end, failure.
    pub(crate) fn on_media_event(&mut self, ev: &PlayerEvent) {
        match ev {
            PlayerEvent::FileLoaded { duration_ms, title } => {
                let Some(c) = &mut self.items.current else { return };
                let Phase::Loading(m) = &c.phase else { return };
                let mut m = m.clone();
                m.duration_ms = *duration_ms;
                m.title = title.clone();
                c.phase = Phase::Loaded(m);
                self.update_status();
            }
            PlayerEvent::Buffering(buffering) => {
                let Some(m) = self.media_mut() else { return };
                m.buffering = *buffering;
                let ready = self
                    .items
                    .current
                    .as_ref()
                    .is_some_and(|c| matches!(c.status, MediaStatus::Ready { .. }));
                if *buffering {
                    if ready {
                        self.change_status(MediaStatus::Stalled);
                    }
                } else {
                    self.update_status();
                }
            }
            PlayerEvent::CacheAhead { ms, eof } => {
                let Some(m) = self.media_mut() else { return };
                m.cache_ms = *ms;
                m.cache_eof = *eof;
                self.update_status();
            }
            PlayerEvent::Eof => {
                // A late EOF of the previous file must not end the item loading now.
                if self.loaded_media().is_none() {
                    return;
                }
                if let Some(item_id) = self.loaded_item() {
                    self.send(ClientMsg::ItemEnded { item_id });
                }
            }
            PlayerEvent::LoadFailed { message } => {
                if self.media_mut().is_none() {
                    return;
                }
                self.emit(UiEvent::Error(format!(
                    "The player could not open the media: {message}"
                )));
                self.fail(message.clone());
            }
            _ => {}
        }
    }

    /// Loading/Stalled → Ready once there is a reserve (spec §6.4).
    fn update_status(&mut self) {
        let Some(m) = self.loaded_media() else { return };
        if m.buffering {
            return;
        }
        let Some(c) = &self.items.current else { return };
        if !matches!(c.status, MediaStatus::Loading | MediaStatus::Stalled) {
            return;
        }
        let reserve_ms = self
            .conn
            .room
            .as_ref()
            .map_or(DEFAULT_RESERVE_MS, |r| u64::from(r.settings.resume_buffer_secs) * 1000);
        // A player that cannot tell its cache ahead (VLC) is trusted once it is not buffering.
        let blind = self.player.capabilities().is_some_and(|c| !c.cache_ahead);
        if m.local() || m.cache_eof || blind || m.cache_ms >= reserve_ms {
            let status = MediaStatus::Ready { duration_ms: m.duration_ms, title: m.title.clone() };
            self.change_status(status);
        }
    }

    /// The client is the source of truth for its own status. If the server shows something
    /// else for the item I have (e.g. it restarted the same item and reset everyone to
    /// Loading), say it again; otherwise the room would wait for me forever. The details of
    /// a status are the server's to keep as it likes (it cuts long texts): only its kind counts.
    pub(crate) fn reassert_status(&mut self) {
        let (Some(me), Some(room), Some(c)) = (self.conn.me, &self.conn.room, &self.items.current)
        else {
            return;
        };
        if Some(c.id) != self.current_item_id() {
            return;
        }
        let server_view = room.participants.iter().find(|p| p.id == me).map(|p| &p.status);
        if server_view.is_some_and(|s| discriminant(s) != discriminant(&c.status)) {
            self.send_status();
        }
    }

    /// The item after the current one in the playlist.
    fn next_item(&self) -> Option<&sppy_proto::Item> {
        let id = self.loaded_item()?;
        let list = &self.conn.playlist;
        let pos = list.iter().position(|i| i.item_id == id)?;
        list.get(pos + 1)
    }

    /// Preload mode: fetch the item after the current one in the background, unless this
    /// machine has it already.
    pub(crate) fn maybe_prefetch(&mut self) {
        if !self.settings.prefetch_next || self.settings.mode != crate::api::DeliveryMode::Preload {
            return;
        }
        let Some(next) = self.next_item().cloned() else { return };
        if matches!(next.source, Source::File { .. }) {
            let request = self.locate_request(&next);
            self.out.push(Effect::Locate {
                item_id: next.item_id,
                purpose: Purpose::Next,
                request,
                epoch: self.epoch,
            });
        }
    }

    pub(crate) fn on_next_located(&mut self, id: ItemId, found: Located) {
        let Some(next) = self.next_item().filter(|n| n.item_id == id).cloned() else { return };
        let Source::File { file_id } = &next.source else { return };
        // Without a fingerprint, my folders may have it: nothing to tell yet.
        let may_be_local = next.fingerprint.is_none() && self.local.indexed_files != Some(0);
        if found.cached.is_some()
            || found.local.is_some()
            || may_be_local
            || self.items.has_override(id)
        {
            return;
        }
        let subtitles =
            crate::media::order_subtitles(&next.subtitles, &self.settings.languages.subtitles);
        if let Some(job) = self.download_job(id, file_id, &subtitles) {
            self.out.push(Effect::Download { job, priority: Priority::Prefetch });
        }
    }

    /// Library files of the playlist: never evicted.
    fn protected_files(&self) -> HashSet<FileId> {
        self.conn
            .playlist
            .iter()
            .filter_map(|i| match &i.source {
                Source::File { file_id } => Some(file_id.clone()),
                Source::Url { .. } => None,
            })
            .collect()
    }

    pub(crate) fn download_done(&mut self) {
        let protected = self.protected_files();
        self.out.push(Effect::EvictCache { protected });
    }

    pub(crate) fn clear_cache(&mut self) {
        let protected = self.protected_files();
        self.out.push(Effect::ClearCache { protected });
    }

    pub(crate) fn set_media_folders(&mut self, folders: Vec<std::path::PathBuf>) {
        self.local.indexed_files = None;
        self.out.push(Effect::ScanLocal(folders));
    }

    pub(crate) fn set_mode(&mut self, mode: crate::api::DeliveryMode) {
        self.settings.mode = mode;
        self.local.mode = mode;
    }
}

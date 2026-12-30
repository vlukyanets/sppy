//! What my player says of the item, fetching the next one ahead, keeping the cache.

use std::collections::HashSet;

use sppy_player_types::PlayerEvent;
use sppy_proto::{FileId, ItemId, Repeat, Source};

use crate::ClientMachine;
use crate::io::{Effect, Located, Priority, Purpose};
use crate::item::{Media, Phase, Reserve};

/// The reserve a streamed item needs before it counts as ready, when the room has no
/// setting for it.
const DEFAULT_RESERVE_MS: u64 = 10_000;
/// A seek that lands this close to where the player ended leaves it at the end.
pub(crate) const AT_THE_END_MS: u64 = 500;

impl ClientMachine {
    /// The media the player has, loaded or still loading.
    pub(crate) fn media_mut(&mut self) -> Option<&mut Media> {
        match &mut self.items.current.as_mut()?.phase {
            Phase::Opening(m) | Phase::Following(m) => Some(m),
            _ => None,
        }
    }

    pub(crate) fn loaded_media(&self) -> Option<&Media> {
        match &self.items.current.as_ref()?.phase {
            Phase::Following(m) => Some(m),
            _ => None,
        }
    }

    /// Events about the file itself: opened, buffering, cache, end, failure.
    pub(crate) fn on_media_event(&mut self, ev: &PlayerEvent) {
        match ev {
            PlayerEvent::FileLoaded { duration_ms, title } => {
                let Some(c) = &mut self.items.current else { return };
                let Phase::Opening(m) = &c.phase else { return };
                let mut m = m.clone();
                m.duration_ms = *duration_ms;
                m.ends_at = *duration_ms;
                m.title = title.clone();
                c.phase = Phase::Following(m);
                self.update_reserve();
            }
            PlayerEvent::Buffering(buffering) => {
                let Some(m) = self.media_mut() else { return };
                m.buffering = *buffering;
                if !*buffering {
                    self.update_reserve();
                } else if m.reserve == Reserve::Full {
                    m.reserve = Reserve::RanOut;
                }
            }
            PlayerEvent::CacheAhead { ms, eof } => {
                let Some(m) = self.media_mut() else { return };
                m.cache_ms = *ms;
                m.cache_eof = *eof;
                self.update_reserve();
            }
            PlayerEvent::Eof => {
                // A late EOF of the previous file must not end the item loading now.
                if let Some(Phase::Following(m)) = self.items.current.as_mut().map(|c| &mut c.phase)
                {
                    m.ended_at = Some(m.pos_ms);
                    m.ended_before = false;
                    m.ends_at = Some(m.pos_ms);
                }
            }
            PlayerEvent::Seeked { position_ms } => {
                // Landing on the end itself is no way back from it.
                if let Some(m) = self.media_mut()
                    && m.ended_at.is_some_and(|at| position_ms.saturating_add(AT_THE_END_MS) < at)
                {
                    m.ended_at = None;
                }
            }
            PlayerEvent::LoadFailed { message } => {
                if self.media_mut().is_none() {
                    return;
                }
                self.item_broke(message.clone());
            }
            _ => {}
        }
    }

    /// Enough ahead once there is a reserve (spec §6.4).
    fn update_reserve(&mut self) {
        let reserve_ms = self
            .conn
            .room
            .as_ref()
            .map_or(DEFAULT_RESERVE_MS, |r| u64::from(r.settings.resume_buffer_secs) * 1000);
        // A player that cannot tell its cache ahead (VLC) is trusted once it is not buffering.
        let blind = self.player.capabilities().is_some_and(|c| !c.cache_ahead);
        let Some(Phase::Following(m)) = self.items.current.as_mut().map(|c| &mut c.phase) else {
            return;
        };
        if !m.buffering && (m.local() || m.cache_eof || blind || m.cache_ms >= reserve_ms) {
            m.reserve = Reserve::Full;
        }
    }

    /// The item after the current one in the playlist.
    fn next_item(&self) -> Option<&sppy_proto::Item> {
        let id = self.loaded_item()?;
        let list = &self.conn.playlist;
        let pos = list.iter().position(|i| i.item_id == id)?;
        list.get(pos + 1)
    }

    /// Preload mode: once the current item plays from this machine, fetch the one after it in
    /// the background, unless it is here already. Called whenever that may have changed;
    /// what was asked already is not asked again.
    pub(crate) fn maybe_prefetch(&mut self) {
        let on =
            self.settings.prefetch_next && self.settings.mode == crate::api::DeliveryMode::Preload;
        // Without a current item (the player is closed) nobody knows yet what is next.
        if self.items.current.is_some() {
            let next = self.next_item().filter(|_| on).map(|n| &n.source);
            let wanted = match next {
                Some(Source::File { file_id }) => Some(file_id),
                _ => None,
            };
            if self.items.ahead.fetching.as_ref() != wanted {
                self.stop_prefetch();
            }
        }
        if !on {
            return;
        }
        let plays_local = self.items.current.as_ref().is_some_and(
            |c| matches!(&c.phase, Phase::Opening(m) | Phase::Following(m) if m.local()),
        );
        if !plays_local {
            return;
        }
        let Some(next) = self.next_item().cloned() else { return };
        let asked = (next.item_id, next.fingerprint.is_some(), self.local.indexed_files);
        if matches!(next.source, Source::File { .. })
            && self.items.ahead.asked.replace(asked) != Some(asked)
        {
            let request = self.locate_request(&next);
            self.out.push(Effect::Locate {
                item_id: next.item_id,
                purpose: Purpose::Next,
                request,
                epoch: self.epoch,
            });
        }
    }

    /// What is fetched ahead is not wanted any more, unless it is the current item by now.
    pub(crate) fn stop_prefetch(&mut self) {
        let current = self.items.current.as_ref().and_then(|c| c.file_id.as_ref());
        if self.items.ahead.fetching.as_ref() == current {
            return;
        }
        if let Some(file_id) = self.items.ahead.fetching.take() {
            self.items.ahead.asked = None;
            // The `.part` stays for later.
            self.out.push(Effect::CancelDownload(file_id));
        }
    }

    pub(crate) fn on_next_located(&mut self, id: ItemId, found: Located) {
        let Some(next) = self.next_item().filter(|n| n.item_id == id).cloned() else { return };
        let Source::File { file_id } = &next.source else { return };
        if found.local.is_some() {
            self.stop_prefetch();
            return;
        }
        // Without a fingerprint, my folders may have it: nothing to tell yet.
        let may_be_local = next.fingerprint.is_none() && self.local.indexed_files != Some(0);
        if found.cached.is_some() || may_be_local || self.items.has_override(id) {
            return;
        }
        let subtitles =
            crate::media::order_subtitles(&next.subtitles, &self.settings.languages.subtitles);
        if let Some(job) = self.download_job(id, file_id, &subtitles) {
            self.items.ahead.fetching = Some(job.file_id.clone());
            self.trim_cache();
            self.out.push(Effect::Download { job, priority: Priority::Prefetch });
        }
    }

    /// Library files of the playlist: they survive "Clear cache".
    fn playlist_files(&self) -> HashSet<FileId> {
        self.conn
            .playlist
            .iter()
            .filter_map(|i| match &i.source {
                Source::File { file_id } => Some(file_id.clone()),
                Source::Url { .. } => None,
            })
            .collect()
    }

    /// The files of the current item and the next one: they stay whatever the cache's limit.
    fn files_in_use(&self) -> HashSet<FileId> {
        let list = &self.conn.playlist;
        let at = |id: ItemId| list.iter().position(|i| i.item_id == id);
        // After the last one comes the first.
        let repeats = self.conn.room.as_ref().is_some_and(|r| r.repeat == Repeat::All);
        let next = |pos: usize| list.get(pos + 1).or_else(|| list.first().filter(|_| repeats));
        // The room may be at another item than the player.
        [self.current_item_id(), self.loaded_item()]
            .into_iter()
            .flatten()
            .filter_map(at)
            .flat_map(|pos| list.get(pos).into_iter().chain(next(pos)))
            .filter_map(|i| match &i.source {
                Source::File { file_id } => Some(file_id.clone()),
                Source::Url { .. } => None,
            })
            .collect()
    }

    /// Bring the cache back to its limit: when a download is done, and before something new is
    /// fetched, as one that was left half-way stays for later and is never done.
    pub(crate) fn trim_cache(&mut self) {
        let protected = self.files_in_use();
        self.out.push(Effect::EvictCache { protected });
    }

    pub(crate) fn clear_cache(&mut self) {
        let protected = self.playlist_files();
        self.out.push(Effect::ClearCache { protected });
    }

    pub(crate) fn set_media_folders(&mut self, folders: Vec<std::path::PathBuf>) {
        self.local.indexed_files = None;
        self.out.push(Effect::ScanLocal(folders));
    }

    pub(crate) fn set_mode(&mut self, mode: crate::api::DeliveryMode) {
        self.settings.mode = mode;
        self.local.mode = mode;
        if mode == crate::api::DeliveryMode::Stream {
            self.stream_instead_of_downloading();
        }
        self.maybe_prefetch();
    }
}

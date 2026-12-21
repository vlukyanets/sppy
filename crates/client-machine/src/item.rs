//! The current item's way to the player. Each step is a state of its own: looked for on
//! this machine, waiting to be identified, asking about a link, fetching subtitles,
//! downloading, loading, loaded, failed. Leaving a state cancels what belonged to it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use sppy_player_types::{MediaSource, PlayerCmd};
use sppy_proto::{
    ClientMsg, Delivery, FileId, Fingerprint, Item, ItemId, MediaStatus, Source, Subtitle,
};

use crate::ClientMachine;
use crate::api::{DeliveryMode, LinkQuestion, UiEvent};
use crate::io::{DownloadInput, DownloadJob, Effect, LocateRequest, Located, Priority, Purpose};
use crate::media::{
    Resolved, companion_url, file_url, is_allowed_url, is_trusted_site, is_vobsub, link_site,
    order_subtitles, stream_source, subtitle_url,
};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Phase {
    /// Asked the drivers what this machine has of it.
    Locating,
    /// Its fingerprint or the scan of my folders is still missing: it may be here.
    Identifying {
        since_ms: u64,
    },
    /// Someone else's link to a site I have not trusted.
    AskingLink {
        site: String,
    },
    /// VobSub pairs must be on disk before the player opens the item.
    FetchingSubtitles,
    Downloading,
    /// The player was told to open it.
    Loading(Media),
    /// The player has it open.
    Loaded(Media),
    Failed,
}

/// What the player has and reports.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Media {
    pub delivery: Delivery,
    pub buffering: bool,
    pub cache_ms: u64,
    pub cache_eof: bool,
    pub duration_ms: Option<u64>,
    pub title: Option<String>,
    /// The position the player last reported, and when (local time).
    pub pos_ms: u64,
    pub pos_at_ms: u64,
    pub paused: bool,
    pub speed: f64,
    /// When the drift was last sent with the delivery.
    pub last_drift_report_ms: u64,
    /// A jump we did not cause (probably its user seeking): corrections wait until then.
    pub foreign_jump_until: u64,
}

impl Media {
    fn new(delivery: Delivery) -> Media {
        Media {
            delivery,
            buffering: false,
            cache_ms: 0,
            cache_eof: false,
            duration_ms: None,
            title: None,
            pos_ms: 0,
            pos_at_ms: 0,
            paused: true,
            speed: 1.0,
            last_drift_report_ms: 0,
            foreign_jump_until: 0,
        }
    }

    pub fn local(&self) -> bool {
        self.delivery == Delivery::Local
    }
}

/// The item the room plays, as far as my player is concerned.
#[derive(Debug, Clone)]
pub(crate) struct Current {
    pub id: ItemId,
    pub phase: Phase,
    /// What the room was (or is to be) told about it.
    pub status: MediaStatus,
    file_id: Option<FileId>,
    /// Its subtitles in the order the player gets them: preferred language first.
    subtitles: Vec<Subtitle>,
}

/// What is known per item of the server I am on.
#[derive(Debug, Default)]
pub(crate) struct Items {
    pub current: Option<Current>,
    /// Files chosen by hand for an item.
    overrides: HashMap<ItemId, PathBuf>,
    allowed_links: HashSet<ItemId>,
    /// Items whose download failed: streamed instead.
    stream_fallback: HashSet<ItemId>,
    /// Items whose VobSub pairs were fetched (or could not be) once already.
    subtitles_tried: HashSet<ItemId>,
}

/// Cache paths of a library file and of each of its subtitles; `None` if the server sent an
/// id or extension that is not a plain file name.
pub fn cache_paths(
    cache_dir: &Path,
    file_id: &FileId,
    subtitles: &[Subtitle],
) -> Option<(PathBuf, Vec<PathBuf>)> {
    if !file_id.is_well_formed() {
        return None;
    }
    let subs = subtitles
        .iter()
        .map(|s| {
            s.is_well_formed()
                .then(|| cache_dir.join(format!("{}.sub{}.{}", file_id.0, s.index, s.ext)))
        })
        .collect::<Option<_>>()?;
    Some((cache_dir.join(&file_id.0), subs))
}

impl Items {
    pub fn has_override(&self, id: ItemId) -> bool {
        self.overrides.contains_key(&id)
    }
}

impl ClientMachine {
    fn current_is(&self, id: ItemId) -> bool {
        self.items.current.as_ref().is_some_and(|c| c.id == id)
    }

    pub(crate) fn send_status(&mut self) {
        if let Some(c) = &self.items.current {
            let msg = ClientMsg::SetStatus { item_id: c.id, status: c.status.clone() };
            self.send(msg);
        }
    }

    pub(crate) fn set_status(&mut self, status: MediaStatus) {
        if let Some(c) = &mut self.items.current {
            c.status = status;
        }
        self.send_status();
    }

    /// Load the room's current item if the player has something else.
    pub(crate) fn apply_playback(&mut self) {
        if !self.player.is_open() {
            self.tell_no_player();
            return;
        }
        let wanted = self.current_item_id();
        if wanted == self.items.current.as_ref().map(|c| c.id) {
            return;
        }
        self.leave_current();
        if let Some(id) = wanted {
            self.resolve(id);
        }
    }

    /// The current item is left: what was under way for it stops.
    fn leave_current(&mut self) {
        if let Some(c) = self.items.current.take()
            && c.phase == Phase::Downloading
            && let Some(file_id) = c.file_id
        {
            // The `.part` stays for later.
            self.out.push(Effect::CancelDownload(file_id));
        }
        self.on_item_left();
    }

    /// Ids, chosen files and allowed links belong to one server.
    pub(crate) fn leave_server_media(&mut self) {
        self.leave_current();
        self.items = Items::default();
    }

    /// The player is gone: it has nothing loaded any more.
    pub(crate) fn player_lost(&mut self) {
        self.items.current = None;
        self.on_item_left();
    }

    pub(crate) fn on_player_opened(&mut self) {
        self.items.current = None;
        self.follow_on_player_opened();
        self.apply_playback();
    }

    /// The item the player has (or is getting).
    pub(crate) fn loaded_item(&self) -> Option<ItemId> {
        self.items.current.as_ref().map(|c| c.id)
    }

    pub(crate) fn items_on_joined(&mut self) {
        if !self.player.is_open() {
            return;
        }
        // A fresh participant on the server starts as Loading: tell it where I am.
        if self.items.current.is_some() && self.loaded_item() == self.current_item_id() {
            self.send_status();
        }
        self.apply_playback();
    }

    pub(crate) fn items_on_playlist_changed(&mut self) {
        let ids: HashSet<ItemId> = self.conn.playlist.iter().map(|i| i.item_id).collect();
        self.items.overrides.retain(|id, _| ids.contains(id));
        self.items.subtitles_tried.retain(|id| ids.contains(id));
        self.recheck_local();
        // The current item may be known only now.
        self.apply_playback();
    }

    pub(crate) fn on_local_scanned(&mut self, files: usize) {
        self.local.indexed_files = Some(files);
        self.recheck_local();
    }

    /// While the current item is being identified or downloaded, look again once its
    /// fingerprint or my folders' scan may have brought a local copy.
    pub(crate) fn recheck_local(&mut self) {
        let Some(c) = &self.items.current else { return };
        let id = c.id;
        match c.phase {
            Phase::Identifying { .. } => self.resolve(id),
            Phase::Downloading => {
                let Some(item) = self.conn.item(id).cloned() else { return };
                if item.fingerprint.is_some() {
                    let request = self.locate_request(&item);
                    self.out.push(Effect::Locate {
                        item_id: id,
                        purpose: Purpose::Current,
                        request,
                        epoch: self.epoch,
                    });
                }
            }
            _ => {}
        }
    }

    /// Decide how the item reaches the player, as far as can be told without the disk.
    fn resolve(&mut self, id: ItemId) {
        let Some(item) = self.conn.item(id).cloned() else {
            self.items.current = None;
            return;
        };
        let Some(base) = self.media_base() else {
            self.items.current = None;
            return;
        };
        let previous = self.items.current.take().filter(|c| c.id == id);
        let file_id = match &item.source {
            Source::File { file_id } => Some(file_id.clone()),
            Source::Url { .. } => None,
        };
        let subtitles = order_subtitles(&item.subtitles, &self.settings.languages.subtitles);
        self.items.current = Some(Current {
            id,
            phase: Phase::Locating,
            status: MediaStatus::Loading,
            file_id: file_id.clone(),
            subtitles,
        });
        match &item.source {
            Source::File { file_id } if !file_id.is_well_formed() => {
                let reason = "The server sent a malformed file id: not playing it".to_owned();
                self.emit(UiEvent::Error(reason.clone()));
                self.fail(reason);
            }
            Source::File { .. } => {
                if !self.items.overrides.contains_key(&id)
                    && let Some(since_ms) = self.identifying_since(&item, previous.as_ref())
                {
                    let was =
                        previous.is_some_and(|p| matches!(p.phase, Phase::Identifying { .. }));
                    self.set_phase(Phase::Identifying { since_ms });
                    if !was {
                        self.send_status();
                    }
                    return;
                }
                let request = self.locate_request(&item);
                self.out.push(Effect::Locate {
                    item_id: id,
                    purpose: Purpose::Current,
                    request,
                    epoch: self.epoch,
                });
            }
            Source::Url { url } => {
                if is_allowed_url(url)
                    && let Some(site) = self.needs_asking(&item)
                {
                    self.ask_link(site);
                    return;
                }
                match stream_source(&base, &item) {
                    Resolved::Stream { media, subtitles } => {
                        self.load(media, subtitles, Delivery::Stream)
                    }
                    Resolved::Rejected { reason } => {
                        self.emit(UiEvent::Error(reason.clone()));
                        self.fail(reason);
                    }
                    other => unreachable!("a link resolves to a stream or nothing: {other:?}"),
                }
            }
        }
    }

    /// Where the server's media are read, once the server knows me.
    fn media_base(&self) -> Option<String> {
        self.conn.relay_base.clone().filter(|_| self.conn.joined)
    }

    pub(crate) fn set_phase(&mut self, phase: Phase) {
        if let Some(c) = &mut self.items.current {
            c.phase = phase;
        }
    }

    /// Since when to hold off downloading or streaming `item`: my folders may have it, but
    /// its fingerprint or the folder scan is still missing. Gives up after a while.
    fn identifying_since(&self, item: &Item, previous: Option<&Current>) -> Option<u64> {
        let unknown = item.fingerprint.is_none() || self.local.indexed_files.is_none();
        let have_files = self.local.indexed_files != Some(0);
        let since_ms = match previous.map(|p| &p.phase) {
            Some(Phase::Identifying { since_ms }) => *since_ms,
            _ => self.now,
        };
        let waited = self.now.saturating_sub(since_ms);
        (unknown && have_files && waited < self.settings.identify_wait_ms).then_some(since_ms)
    }

    pub(crate) fn locate_request(&self, item: &Item) -> LocateRequest {
        let file_id = match &item.source {
            Source::File { file_id } => Some(file_id.clone()),
            Source::Url { .. } => None,
        };
        let subtitles = order_subtitles(&item.subtitles, &self.settings.languages.subtitles);
        let subtitle_paths = file_id
            .as_ref()
            .and_then(|f| cache_paths(&self.settings.cache_dir, f, &subtitles))
            .map(|(_, subs)| subs)
            .unwrap_or_default();
        LocateRequest { fingerprint: item.fingerprint.clone(), file_id, subtitle_paths }
    }

    pub(crate) fn on_located(&mut self, id: ItemId, purpose: Purpose, found: Located) {
        if purpose == Purpose::Next {
            self.on_next_located(id, found);
            return;
        }
        let Some(c) = &self.items.current else { return };
        if c.id != id {
            return;
        }
        match c.phase {
            Phase::Locating => self.located(found),
            Phase::Downloading => {
                let Some(path) = self.items.overrides.get(&id).cloned().or(found.local.clone())
                else {
                    return;
                };
                if let Some(file_id) = c.file_id.clone() {
                    self.out.push(Effect::CancelDownload(file_id));
                }
                let subtitles = self.subtitle_sources(&found.subtitles_present);
                self.load(MediaSource::Path(path), subtitles, Delivery::Local);
            }
            _ => {}
        }
    }

    /// Spec §7.1: a local copy, then a completed cache entry, then the delivery mode.
    fn located(&mut self, found: Located) {
        let Some(c) = self.items.current.clone() else { return };
        let (Some(file_id), Some(base)) = (c.file_id.clone(), self.media_base()) else { return };
        let paths = cache_paths(&self.settings.cache_dir, &file_id, &c.subtitles);
        let present = |i: usize| found.subtitles_present.get(i).copied().unwrap_or(false);
        if let Some((_, subs)) = &paths
            && !self.items.subtitles_tried.contains(&c.id)
        {
            let missing: Vec<(String, PathBuf)> = c
                .subtitles
                .iter()
                .zip(subs)
                .enumerate()
                .filter(|(i, (s, _))| is_vobsub(s) && !present(*i))
                .flat_map(|(_, (s, path))| {
                    [
                        (subtitle_url(&base, &file_id.0, s.index), path.clone()),
                        (companion_url(&base, &file_id.0, s.index), path.with_extension("sub")),
                    ]
                })
                .collect();
            if !missing.is_empty() {
                // The item starts when they are here (or could not be fetched).
                self.set_phase(Phase::FetchingSubtitles);
                self.out.push(Effect::FetchSubtitles {
                    item_id: c.id,
                    files: missing,
                    epoch: self.epoch,
                });
                return;
            }
        }
        // Chosen again later, it fetches them again if they are gone by then.
        self.items.subtitles_tried.remove(&c.id);
        if let Some(path) = self.items.overrides.get(&c.id).cloned().or(found.local.clone()) {
            let subtitles = self.subtitle_sources(&found.subtitles_present);
            self.load(MediaSource::Path(path), subtitles, Delivery::Local);
        } else if let Some(path) = found.cached.clone() {
            let subtitles = paths
                .map(|(_, subs)| subs)
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .filter(|(i, _)| present(*i))
                .map(|(_, p)| MediaSource::Path(p))
                .collect();
            self.load(MediaSource::Path(path), subtitles, Delivery::Local);
        } else if self.settings.mode == DeliveryMode::Preload
            && !self.items.stream_fallback.contains(&c.id)
            && let Some(job) = self.download_job(c.id, &file_id, &c.subtitles)
        {
            self.start_download(job);
        } else {
            let subtitles = self.subtitle_sources(&found.subtitles_present);
            self.load(MediaSource::Url(file_url(&base, &file_id.0)), subtitles, Delivery::Stream);
        }
    }

    /// Subtitles of the current library item for the player: URLs, except VobSub pairs,
    /// which must be local files; a VobSub not on disk is left out.
    fn subtitle_sources(&self, present: &[bool]) -> Vec<MediaSource> {
        let Some(c) = &self.items.current else { return Vec::new() };
        let (Some(file_id), Some(base)) = (&c.file_id, self.media_base()) else {
            return Vec::new();
        };
        let Some((_, paths)) = cache_paths(&self.settings.cache_dir, file_id, &c.subtitles) else {
            return Vec::new();
        };
        c.subtitles
            .iter()
            .zip(paths)
            .enumerate()
            .filter_map(|(i, (s, path))| {
                if is_vobsub(s) {
                    present.get(i).copied().unwrap_or(false).then_some(MediaSource::Path(path))
                } else {
                    Some(MediaSource::Url(subtitle_url(&base, &file_id.0, s.index)))
                }
            })
            .collect()
    }

    pub(crate) fn download_job(
        &self,
        id: ItemId,
        file_id: &FileId,
        subtitles: &[Subtitle],
    ) -> Option<DownloadJob> {
        let base = self.media_base()?;
        let (dest, sub_paths) = cache_paths(&self.settings.cache_dir, file_id, subtitles)?;
        let fingerprint: Option<Fingerprint> =
            self.conn.item(id).and_then(|i| i.fingerprint.clone());
        let subs = subtitles
            .iter()
            .zip(sub_paths)
            .flat_map(|(s, path)| {
                let mut v = vec![(subtitle_url(&base, &file_id.0, s.index), path.clone())];
                if is_vobsub(s) {
                    v.push((companion_url(&base, &file_id.0, s.index), path.with_extension("sub")));
                }
                v
            })
            .collect();
        Some(DownloadJob {
            file_id: file_id.clone(),
            url: file_url(&base, &file_id.0),
            dest,
            subs,
            total_hint: fingerprint.as_ref().map(|f| f.size),
            hash: fingerprint.map(|f| f.hash),
            max_bytes: self.settings.cache_limit_bytes,
        })
    }

    fn start_download(&mut self, job: DownloadJob) {
        let Some(id) = self.loaded_item() else { return };
        let total = job.total_hint.unwrap_or(0);
        self.set_phase(Phase::Downloading);
        self.set_status(MediaStatus::Loading);
        self.send(ClientMsg::Progress {
            item_id: id,
            delivery: Delivery::Download { bytes: 0, total },
            drift_ms: None,
        });
        self.osd("Downloading…");
        self.out.push(Effect::Download { job, priority: Priority::Current });
    }

    /// Hand the media to the player.
    fn load(&mut self, media: MediaSource, subtitles: Vec<MediaSource>, delivery: Delivery) {
        let Some(id) = self.loaded_item() else { return };
        let local = delivery == Delivery::Local;
        self.set_phase(Phase::Loading(Media::new(delivery.clone())));
        self.on_load_issued();
        self.player_cmd(PlayerCmd::SetTrackLanguages(self.settings.languages.clone()));
        self.player_cmd(PlayerCmd::Load { media, subtitles });
        self.set_status(MediaStatus::Loading);
        self.send(ClientMsg::Progress { item_id: id, delivery, drift_ms: None });
        if local {
            self.maybe_prefetch();
        }
    }

    pub(crate) fn fail(&mut self, message: String) {
        self.set_phase(Phase::Failed);
        self.set_status(MediaStatus::Failed { message });
    }

    pub(crate) fn on_download(&mut self, ev: DownloadInput) {
        let downloading = |c: &Current, f: &FileId| {
            c.phase == Phase::Downloading && c.file_id.as_ref() == Some(f)
        };
        match ev {
            DownloadInput::Progress { file_id, bytes, total } => {
                if let Some(c) = &self.items.current
                    && downloading(c, &file_id)
                {
                    let item_id = c.id;
                    self.send(ClientMsg::Progress {
                        item_id,
                        delivery: Delivery::Download { bytes, total },
                        drift_ms: None,
                    });
                }
            }
            DownloadInput::Done { file_id } => {
                self.download_done();
                if let Some(c) = &self.items.current
                    && downloading(c, &file_id)
                {
                    let id = c.id;
                    self.osd("Download complete");
                    self.resolve(id);
                }
            }
            DownloadInput::Failed { file_id, attempts } => {
                if let Some(c) = &self.items.current
                    && downloading(c, &file_id)
                {
                    let id = c.id;
                    tracing::warn!("download failed after {attempts} attempts; streaming instead");
                    self.items.stream_fallback.insert(id);
                    self.resolve(id);
                }
            }
        }
    }

    pub(crate) fn on_subtitles_fetched(&mut self, id: ItemId) {
        let fetching = self
            .items
            .current
            .as_ref()
            .is_some_and(|c| c.id == id && c.phase == Phase::FetchingSubtitles);
        if fetching {
            self.items.subtitles_tried.insert(id);
            self.resolve(id);
        }
    }

    pub(crate) fn choose_local_file(&mut self, item_id: ItemId, path: PathBuf) {
        if self.conn.item(item_id).is_some() {
            self.out.push(Effect::Fingerprint { item_id, path, epoch: self.epoch });
        }
    }

    pub(crate) fn on_fingerprinted(
        &mut self,
        item_id: ItemId,
        path: PathBuf,
        result: Result<Fingerprint, String>,
    ) {
        let Some(item) = self.conn.item(item_id) else { return };
        match result {
            Ok(fp) if item.fingerprint.as_ref() == Some(&fp) => {}
            Ok(_) => self.emit(UiEvent::Error(
                "The file does not match the server's copy; sync will rely on the position only"
                    .into(),
            )),
            Err(_) => {
                self.emit(UiEvent::Error(format!("Cannot read {}", path.display())));
                return;
            }
        }
        self.items.overrides.insert(item_id, path);
        if self.current_is(item_id) {
            self.leave_current();
            self.apply_playback();
        }
    }

    /// Someone else's link to a site I have not trusted: ask first, since the player would
    /// connect to that site (and show it my address).
    fn needs_asking(&self, item: &Item) -> Option<String> {
        let Source::Url { url } = &item.source else { return None };
        if Some(item.added_by) == self.conn.me || self.items.allowed_links.contains(&item.item_id) {
            return None;
        }
        let site = link_site(url).unwrap_or_else(|| url.clone());
        (!is_trusted_site(&site, &self.settings.trusted_sites)).then_some(site)
    }

    fn ask_link(&mut self, site: String) {
        self.set_phase(Phase::AskingLink { site: site.clone() });
        self.set_status(MediaStatus::Loading);
        self.osd(&format!("A link to {site}: open it from the sppy window"));
    }

    pub(crate) fn link_question(&self) -> Option<LinkQuestion> {
        let c = self.items.current.as_ref()?;
        let Phase::AskingLink { site } = &c.phase else { return None };
        let added_by = self
            .conn
            .item(c.id)
            .and_then(|i| Some(crate::notice::nickname(self.conn.room.as_ref()?, i.added_by)))
            .unwrap_or_default();
        Some(LinkQuestion { item_id: c.id, site: site.clone(), added_by })
    }

    /// The link asked about may be opened now: resolve the current item again.
    fn reload_asked_link(&mut self) {
        let Some(c) = &self.items.current else { return };
        if !matches!(c.phase, Phase::AskingLink { .. }) {
            return;
        }
        let id = c.id;
        if let Some(item) = self.conn.item(id).cloned()
            && self.needs_asking(&item).is_none()
        {
            self.resolve(id);
        }
    }

    pub(crate) fn allow_link(&mut self, id: ItemId) {
        self.items.allowed_links.insert(id);
        self.reload_asked_link();
    }

    pub(crate) fn set_trusted_sites(&mut self, sites: Vec<String>) {
        self.settings.trusted_sites = sites;
        self.reload_asked_link();
    }

    pub(crate) fn skip_link(&mut self, id: ItemId) {
        let Some(c) = &self.items.current else { return };
        if c.id != id {
            return;
        }
        if let Phase::AskingLink { site } = &c.phase {
            let message = format!("Skipped the link to {site}");
            self.fail(message);
        }
    }

    /// Gives up waiting for a fingerprint once the time is up.
    pub(crate) fn items_on_tick(&mut self) {
        if self.items.current.as_ref().is_some_and(|c| matches!(c.phase, Phase::Identifying { .. }))
        {
            self.recheck_local();
        }
    }
}

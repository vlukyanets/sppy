//! The current item's way to the player. Each step is a state of its own: looked for on
//! this machine, waiting to be identified, asking about a link, fetching subtitles,
//! downloading, loading, loaded, failed. Leaving a state cancels what belonged to it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use sppy_common::weblink::WebLink;
use sppy_player_types::{MediaSource, PlayerCmd};
use sppy_proto::{Delivery, FileId, Fingerprint, Item, ItemId, Source, Subtitle};

use crate::ClientMachine;
use crate::api::{DeliveryMode, LinkQuestion, UiEvent};
use crate::io::{DownloadInput, DownloadJob, Effect, LocateRequest, Located, Priority, Purpose};
use crate::media::{
    Resolved, companion_url, file_url, is_vobsub, order_subtitles, plays_unasked, stream_source,
    subtitle_url,
};

/// How long the player may still open an item after the command to failed.
const REFUSED_GRACE_MS: u64 = 5_000;

/// How far my player is with the current item.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Phase {
    /// Not in the player's hands yet.
    Preparing(Step),
    /// The player was told to open it.
    Opening(Media),
    /// The player has it open and goes where the room is.
    Following(Media),
    /// It will not play here.
    Unable { message: String },
}

/// What has to happen before the player can open an item.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    /// Asked the drivers what this machine has of it.
    Locating,
    /// Its fingerprint or the scan of my folders is still missing: it may be here.
    Identifying {
        since_ms: u64,
    },
    /// A link I did not add here, to a site I have not trusted.
    AskingLink(WebLink),
    /// VobSub pairs must be on disk before the player opens the item.
    FetchingSubtitles,
    Downloading {
        bytes: u64,
        total: u64,
    },
}

/// Whether the player has enough ahead to play on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reserve {
    /// Not since it opened the item.
    Filling,
    Full,
    /// It had enough, and ran out of it.
    RanOut,
}

/// What the player has and reports.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Media {
    pub delivery: Delivery,
    pub buffering: bool,
    pub reserve: Reserve,
    pub cache_ms: u64,
    pub cache_eof: bool,
    pub duration_ms: Option<u64>,
    pub title: Option<String>,
    /// The position the player last reported, and when (local time).
    pub pos_ms: u64,
    pub pos_at_ms: u64,
    pub paused: bool,
    pub speed: f64,
    /// The position it last reported before it reached the end, while it stands there.
    pub ended_at: Option<u64>,
    /// It got there in an earlier run: in this one it has ended only if the room is there too.
    pub ended_before: bool,
    /// Where my copy ends, as far as that is known: at first its length; then where the
    /// player was seen to stop, which can be seconds before that when the sound is longer.
    pub ends_at: Option<u64>,
    /// How far from the room it played when that was last measured, if the room has not
    /// started, stopped or jumped since, nor has the player been sent after it.
    pub drift_ms: Option<i64>,
    /// When that was.
    pub drift_at_ms: u64,
    /// A jump we did not cause (probably its user seeking): corrections wait until then.
    pub foreign_jump_until: u64,
}

impl Media {
    /// Handed to a player that is `paused` or not and runs at `speed`: it opens it as it is.
    fn new(delivery: Delivery, paused: bool, speed: f64) -> Media {
        Media {
            delivery,
            buffering: false,
            reserve: Reserve::Filling,
            cache_ms: 0,
            cache_eof: false,
            duration_ms: None,
            title: None,
            pos_ms: 0,
            pos_at_ms: 0,
            paused,
            speed,
            ended_at: None,
            ended_before: false,
            ends_at: None,
            drift_ms: None,
            drift_at_ms: 0,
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
    pub file_id: Option<FileId>,
    /// Its subtitles in the order the player gets them: preferred language first.
    subtitles: Vec<Subtitle>,
    /// The player could not open it, or lost it.
    pub broken: bool,
    /// The connection was lost since it was handed to the player: should the player lose it
    /// too, that is why, and it is opened once more.
    pub cut_off: bool,
    /// What the player was last told to open for it.
    load: Option<PlayerCmd>,
    /// When the player refused that, and why.
    refused: Option<(u64, String)>,
}

/// What is known per item of the server I am on.
#[derive(Debug, Default)]
pub(crate) struct Items {
    pub current: Option<Current>,
    /// Files chosen by hand for an item.
    overrides: HashMap<ItemId, PathBuf>,
    /// Files on this machine that this player could not open for the item.
    unplayable: HashSet<(ItemId, PathBuf)>,
    allowed_links: HashSet<WebLink>,
    /// Items whose download failed: streamed instead.
    pub stream_fallback: HashSet<ItemId>,
    /// Items whose VobSub pairs were fetched (or could not be) once already.
    subtitles_tried: HashSet<ItemId>,
    pub ahead: Ahead,
    /// The player still has the item before the current one.
    before_open: bool,
}

/// Fetching the next item ahead.
#[derive(Debug, Default)]
pub(crate) struct Ahead {
    /// What was last looked for on this machine, and what was known then: whether the item
    /// had a fingerprint, and how many files my folders had.
    pub asked: Option<(ItemId, bool, Option<usize>)>,
    /// The file being fetched.
    pub fetching: Option<FileId>,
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

    /// Load the room's current item if the player has something else.
    pub(crate) fn apply_playback(&mut self) {
        if !self.player.is_open() {
            return;
        }
        let wanted = self.current_item_id();
        if wanted == self.items.current.as_ref().map(|c| c.id) {
            if wanted.is_none() {
                // The one before may still play: an item not in the playlist came between.
                self.pause_item_before();
            }
            return;
        }
        match wanted {
            Some(id) => {
                self.leave_current();
                self.resolve(id);
            }
            None => self.leave_for_nothing(),
        }
    }

    /// The current item is left: what was under way for it stops.
    fn leave_current(&mut self) {
        if matches!(
            self.items.current.as_ref().map(|c| &c.phase),
            Some(Phase::Opening(_) | Phase::Following(_))
        ) {
            self.items.before_open = true;
        }
        self.drop_current();
    }

    /// Forget the current item, and stop what is fetched for it: another item's download
    /// would wait for it.
    fn drop_current(&mut self) {
        if let Some(c) = self.items.current.take() {
            match (c.phase, c.file_id) {
                // The `.part` stays for later.
                (Phase::Preparing(Step::Downloading { .. }), Some(file_id)) => {
                    self.out.push(Effect::CancelDownload(file_id))
                }
                (Phase::Preparing(Step::FetchingSubtitles), _) => {
                    self.out.push(Effect::CancelSubtitles)
                }
                _ => {}
            }
        }
        self.on_item_left();
    }

    /// The current item is left, and none is there to take its place: the player does not
    /// play it on alone. Its window stays open.
    fn leave_for_nothing(&mut self) {
        self.leave_current();
        self.stop_prefetch();
        // Its user may have played on the item before while the next one was prepared.
        self.items.before_open |= !self.player.paused;
        self.pause_item_before();
    }

    fn pause_item_before(&mut self) {
        if std::mem::take(&mut self.items.before_open) {
            self.pause_player();
        }
    }

    /// Ids, chosen files and allowed links belong to one server.
    pub(crate) fn leave_server_media(&mut self) {
        self.leave_for_nothing();
        self.items = Items::default();
    }

    /// The player is gone: it has nothing loaded any more.
    pub(crate) fn player_lost(&mut self) {
        self.items.before_open = false;
        self.drop_current();
    }

    pub(crate) fn on_player_opened(&mut self) {
        self.items.current = None;
        // This one may be able to.
        self.items.unplayable.clear();
        self.follow_on_player_opened();
        self.apply_playback();
    }

    /// The item the player has (or is getting).
    pub(crate) fn loaded_item(&self) -> Option<ItemId> {
        self.items.current.as_ref().map(|c| c.id)
    }

    pub(crate) fn items_on_joined(&mut self) {
        // Downloads may work again. What plays as a stream, or is about to, stays one: a
        // download would take it out of the room's playback.
        let streamed = self
            .items
            .current
            .as_ref()
            .filter(|c| matches!(c.phase, Phase::Opening(_) | Phase::Following(_)))
            .map(|c| c.id);
        self.items.stream_fallback.retain(|id| Some(*id) == streamed);
        let wanted = self.current_item_id();
        if let Some(c) = &mut self.items.current
            && Some(c.id) == wanted
        {
            c.cut_off = true;
            if c.broken {
                let id = c.id;
                self.resolve(id);
            }
        }
        self.apply_playback();
        // The playlist may have changed while I was away, and a download ahead have failed.
        self.items.ahead.asked = None;
        self.maybe_prefetch();
    }

    /// The player could not open the item, or lost it. After a lost connection it is opened
    /// once more: the player may have tried until just after I was back.
    pub(crate) fn item_broke(&mut self, message: String) {
        let joined = self.conn.joined;
        let Some(c) = &mut self.items.current else { return };
        if c.cut_off && joined {
            let id = c.id;
            if matches!(c.phase, Phase::Opening(_)) {
                // It never played: a download takes nothing away.
                self.items.stream_fallback.remove(&id);
            }
            self.resolve(id);
            return;
        }
        // A copy on this machine is only one way to the item.
        if let Some(PlayerCmd::Load { media: MediaSource::Path(path), .. }) = &c.load {
            let (id, path) = (c.id, path.clone());
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            self.emit(UiEvent::Error(format!(
                "The player could not open {name} ({message}). Trying another copy"
            )));
            if self.items.overrides.get(&id) == Some(&path) {
                self.items.overrides.remove(&id);
            }
            self.items.unplayable.insert((id, path));
            self.resolve(id);
            return;
        }
        c.broken = true;
        self.emit(UiEvent::Error(format!("The player could not open the media: {message}")));
        self.fail(message);
    }

    /// Why the player does not have the current item, if it could not open it.
    pub(crate) fn broken(&self) -> Option<String> {
        match self.items.current.as_ref().filter(|c| c.broken).map(|c| &c.phase) {
            Some(Phase::Unable { message }) => Some(message.clone()),
            _ => None,
        }
    }

    /// Open the item that broke once more, as if it were new here: whatever was wrong with a
    /// copy or a download may be over, too.
    pub(crate) fn retry_item(&mut self) {
        let Some(id) = self.items.current.as_ref().filter(|c| c.broken).map(|c| c.id) else {
            return;
        };
        self.items.unplayable.retain(|(item, _)| *item != id);
        self.items.stream_fallback.remove(&id);
        self.resolve(id);
    }

    /// No event tells of a command to open that failed. One that was only answered too late
    /// may still have worked: the player gets [`REFUSED_GRACE_MS`] to show it.
    pub(crate) fn load_refused(&mut self, cmd: &PlayerCmd, message: String) {
        let now = self.now;
        if let Some(c) = &mut self.items.current
            && matches!(c.phase, Phase::Opening(_))
            && c.load.as_ref() == Some(cmd)
        {
            c.refused = Some((now, message));
        }
    }

    fn give_up_refused(&mut self) {
        let now = self.now;
        if let Some(c) = &mut self.items.current
            && matches!(c.phase, Phase::Opening(_))
            && let Some((_, message)) =
                c.refused.take_if(|(at, _)| now.saturating_sub(*at) >= REFUSED_GRACE_MS)
        {
            // It may never have let go of the item before.
            self.items.before_open |= !self.player.paused;
            self.item_broke(message);
        }
    }

    pub(crate) fn items_on_playlist_changed(&mut self) {
        let ids: HashSet<ItemId> = self.conn.playlist.iter().map(|i| i.item_id).collect();
        self.items.overrides.retain(|id, _| ids.contains(id));
        self.items.unplayable.retain(|(id, _)| ids.contains(id));
        self.items.subtitles_tried.retain(|id| ids.contains(id));
        self.recheck_local();
        self.recheck_link();
        // The current item may be known only now.
        self.apply_playback();
        self.maybe_prefetch();
    }

    pub(crate) fn on_local_scanned(&mut self, files: usize) {
        self.local.indexed_files = Some(files);
        // The files may be others now.
        self.items.unplayable.clear();
        self.recheck_local();
        self.maybe_prefetch();
    }

    /// While the current item is being identified or downloaded, look again once its
    /// fingerprint or my folders' scan may have brought a local copy.
    pub(crate) fn recheck_local(&mut self) {
        let Some(c) = &self.items.current else { return };
        let id = c.id;
        match c.phase {
            Phase::Preparing(Step::Identifying { .. }) => self.resolve(id),
            Phase::Preparing(Step::Downloading { .. }) => {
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
            phase: Phase::Preparing(Step::Locating),
            file_id: file_id.clone(),
            subtitles,
            broken: false,
            cut_off: false,
            load: None,
            refused: None,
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
                    self.set_phase(Phase::Preparing(Step::Identifying { since_ms }));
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
                if let Some(link) = WebLink::parse(url)
                    && self.needs_asking(&link)
                {
                    self.ask_link(link);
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
        match phase {
            // Over in a moment: mostly the item is opened right after it.
            Phase::Preparing(Step::Locating) => {}
            Phase::Opening(_) | Phase::Following(_) => self.items.before_open = false,
            // This can take long, or for ever: the item before does not play on meanwhile.
            Phase::Preparing(_) | Phase::Unable { .. } => self.pause_item_before(),
        }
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
            Some(Phase::Preparing(Step::Identifying { since_ms })) => *since_ms,
            // That was waited for before the download.
            Some(Phase::Preparing(Step::Downloading { .. })) => return None,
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

    pub(crate) fn on_located(&mut self, id: ItemId, purpose: Purpose, mut found: Located) {
        if purpose == Purpose::Next {
            self.on_next_located(id, found);
            return;
        }
        found.local.take_if(|p| self.items.unplayable.contains(&(id, p.clone())));
        let Some(c) = &self.items.current else { return };
        if c.id != id {
            return;
        }
        match c.phase {
            Phase::Preparing(Step::Locating) => self.located(found),
            Phase::Preparing(Step::Downloading { .. }) => {
                let Some(path) = self.items.overrides.get(&id).cloned().or(found.local.clone())
                else {
                    return;
                };
                if let Some(file_id) = c.file_id.clone() {
                    self.out.push(Effect::CancelDownload(file_id));
                }
                let subtitles = self.subtitle_sources(&found.subtitles_present, false);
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
                self.set_phase(Phase::Preparing(Step::FetchingSubtitles));
                self.trim_cache();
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
            let subtitles = self.subtitle_sources(&found.subtitles_present, false);
            self.load(MediaSource::Path(path), subtitles, Delivery::Local);
        } else if let Some(path) = found.cached.clone()
            && !self.items.unplayable.contains(&(c.id, path.clone()))
        {
            let subtitles = self.subtitle_sources(&found.subtitles_present, true);
            self.load(MediaSource::Path(path), subtitles, Delivery::Local);
        } else if self.settings.mode == DeliveryMode::Preload
            && !self.items.stream_fallback.contains(&c.id)
            // Downloaded again, one that does not open would be the same.
            && found.cached.is_none()
            && let Some(job) = self.download_job(c.id, &file_id, &c.subtitles)
        {
            self.start_download(job);
        } else {
            let subtitles = self.subtitle_sources(&found.subtitles_present, false);
            self.load(MediaSource::Url(file_url(&base, &file_id.0)), subtitles, Delivery::Stream);
        }
    }

    /// Subtitles of the current library item for the player: URLs, except VobSub pairs,
    /// which must be local files; a VobSub not on disk is left out.
    /// `cached`: the item is, and so are the subtitles downloaded with it: those on disk are
    /// taken from there, and the server has the others.
    fn subtitle_sources(&self, present: &[bool], cached: bool) -> Vec<MediaSource> {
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
                let on_disk = present.get(i).copied().unwrap_or(false);
                match (is_vobsub(s), on_disk) {
                    (true, false) => None,
                    (vobsub, true) if vobsub || cached => Some(MediaSource::Path(path)),
                    _ => Some(MediaSource::Url(subtitle_url(&base, &file_id.0, s.index))),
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

    /// The current item is not waited for any longer than its first bytes take.
    pub(crate) fn stream_instead_of_downloading(&mut self) {
        if let Some(c) = &self.items.current
            && matches!(c.phase, Phase::Preparing(Step::Downloading { .. }))
            && let Some(file_id) = c.file_id.clone()
        {
            let id = c.id;
            self.out.push(Effect::CancelDownload(file_id));
            self.resolve(id);
        }
    }

    fn start_download(&mut self, job: DownloadJob) {
        if self.loaded_item().is_none() {
            return;
        }
        self.set_phase(Phase::Preparing(Step::Downloading {
            bytes: 0,
            total: job.total_hint.unwrap_or(0),
        }));
        self.osd("Downloading…");
        self.trim_cache();
        self.out.push(Effect::Download { job, priority: Priority::Current });
    }

    /// Hand the media to the player.
    fn load(&mut self, media: MediaSource, subtitles: Vec<MediaSource>, delivery: Delivery) {
        if self.loaded_item().is_none() {
            return;
        }
        let (paused, speed) = (self.player.paused, self.player.speed);
        self.set_phase(Phase::Opening(Media::new(delivery, paused, speed)));
        self.on_load_issued();
        self.player_cmd(PlayerCmd::SetTrackLanguages(self.settings.languages.clone()));
        let cmd = PlayerCmd::Load { media, subtitles };
        if let Some(c) = &mut self.items.current {
            c.load = Some(cmd.clone());
            c.refused = None;
        }
        self.player_cmd(cmd);
        // The next item's copy may be gone since it was last looked for.
        self.items.ahead.asked = None;
        self.maybe_prefetch();
    }

    pub(crate) fn fail(&mut self, message: String) {
        self.set_phase(Phase::Unable { message });
    }

    pub(crate) fn on_download(&mut self, ev: DownloadInput) {
        let downloading = |c: &Current, f: &FileId| {
            matches!(c.phase, Phase::Preparing(Step::Downloading { .. }))
                && c.file_id.as_ref() == Some(f)
        };
        if let DownloadInput::Done { file_id } | DownloadInput::Failed { file_id, .. } = &ev
            && self.items.ahead.fetching.as_ref() == Some(file_id)
        {
            self.items.ahead.fetching = None;
        }
        match ev {
            DownloadInput::Progress { file_id, bytes, total } => {
                if let Some(c) = &mut self.items.current
                    && downloading(c, &file_id)
                {
                    c.phase = Phase::Preparing(Step::Downloading { bytes, total });
                }
            }
            DownloadInput::Done { file_id } => {
                self.trim_cache();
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
        let fetching =
            self.items.current.as_ref().is_some_and(|c| {
                c.id == id && c.phase == Phase::Preparing(Step::FetchingSubtitles)
            });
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
        self.items.unplayable.remove(&(item_id, path.clone()));
        self.items.overrides.insert(item_id, path);
        if self.current_is(item_id) {
            self.leave_current();
            self.apply_playback();
        }
    }

    /// A link to a site I have not trusted: ask first, since the player would connect to that
    /// site (and show it my address). Who added the item does not count, the server could
    /// name me: only what was added here does.
    fn needs_asking(&self, link: &WebLink) -> bool {
        !self.own_links.contains(link)
            && !self.items.allowed_links.contains(link)
            && !plays_unasked(link, &self.settings.trusted_sites)
    }

    fn ask_link(&mut self, link: WebLink) {
        self.osd(&format!("A link to {}: open it from the sppy window", link.host()));
        self.set_phase(Phase::Preparing(Step::AskingLink(link)));
    }

    pub(crate) fn link_question(&self) -> Option<LinkQuestion> {
        let c = self.items.current.as_ref()?;
        let Phase::Preparing(Step::AskingLink(link)) = &c.phase else { return None };
        let added_by = self
            .conn
            .item(c.id)
            .and_then(|i| Some(crate::notice::nickname(self.conn.room.as_ref()?, i.added_by)))
            .unwrap_or_default();
        Some(LinkQuestion { item_id: c.id, link: link.clone(), added_by })
    }

    /// The question about the current link may be answered, or be about a link that is no
    /// longer the item's: resolve the item again.
    pub(crate) fn recheck_link(&mut self) {
        let Some(c) = &self.items.current else { return };
        let Phase::Preparing(Step::AskingLink(asked)) = &c.phase else { return };
        let id = c.id;
        let Some(item) = self.conn.item(id) else { return };
        let Source::Url { url } = &item.source else { return self.resolve(id) };
        let link = WebLink::parse(url);
        if link.as_ref() != Some(asked) || !self.needs_asking(asked) {
            self.resolve(id);
        }
    }

    pub(crate) fn allow_link(&mut self, link: WebLink) {
        self.items.allowed_links.insert(link);
        self.recheck_link();
    }

    pub(crate) fn set_trusted_sites(&mut self, sites: Vec<String>) {
        self.settings.trusted_sites = sites;
        self.recheck_link();
    }

    pub(crate) fn skip_link(&mut self, id: ItemId) {
        let Some(c) = &self.items.current else { return };
        if c.id != id {
            return;
        }
        if let Phase::Preparing(Step::AskingLink(link)) = &c.phase {
            let message = format!("Skipped the link to {}", link.host());
            self.fail(message);
        }
    }

    /// Gives up waiting for a fingerprint once the time is up.
    pub(crate) fn items_on_tick(&mut self) {
        self.give_up_refused();
        if self
            .items
            .current
            .as_ref()
            .is_some_and(|c| matches!(c.phase, Phase::Preparing(Step::Identifying { .. })))
        {
            self.recheck_local();
        }
    }
}

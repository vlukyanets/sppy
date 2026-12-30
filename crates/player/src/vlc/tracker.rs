//! Turns VLC's polled status into `PlayerEvent`s. Pure: time is passed in.
//!
//! VLC updates the input time in steps of about 250 ms (sometimes 500 ms), but at the step
//! the value is within ~15 ms of the real position. The tracker anchors at the step it
//! observes and extrapolates between steps. A paused input keeps the time of the last
//! step, so the position at the pause is the extrapolated one.

use super::wire::{InputState, Status, ppm_to_speed};
use crate::PlayerEvent;

/// No input this long after a load (and the item before closed) means VLC could not open the media.
pub const LOAD_FAIL_MS: u64 = 1500;
/// Still opening this long after a load: VLC would go on trying (a server that takes the
/// connection and never answers) and say nothing, so sppy gives up.
pub const OPEN_FAIL_MS: u64 = 30_000;
/// VLC pauses an item right after it began to play it (`start-paused`). One that still plays
/// this long after is open without that.
const START_PAUSE_MS: u64 = 1000;
/// An input that goes away this close to its end has ended.
pub const END_WINDOW_MS: u64 = 2000;
/// Extrapolation stops this far past the last step (VLC stalls, or a step is late).
pub const MAX_EXTRAPOLATE_MS: u64 = 750;
/// A step this far from the prediction is a seek made in VLC.
pub const USER_SEEK_MS: u64 = 1000;
/// While paused, a time change this large is a seek made in VLC.
pub const PAUSED_JUMP_MS: u64 = 300;
/// The cache must stay below full this long to count as buffering.
pub const BUFFERING_AFTER_MS: u64 = 500;
/// A status this close to a seek target answers that seek.
pub const SEEK_MATCH_MS: u64 = 1000;
/// VLC may go back to showing the time from before a seek up to this long after it showed
/// the target.
pub const SEEK_UNDONE_MS: u64 = 1000;
/// A paused VLC that shows an old time this long, with nothing left to buffer, stays there.
const SEEK_SETTLED_MS: u64 = 500;
/// Times from before a seek that are remembered: a seek can come on top of others.
const TIMES_BEFORE_SEEK: usize = 16;
/// Steps remembered to undo the polling delay (about 3 s of playback).
const STEP_WINDOW: usize = 12;
/// A seek VLC never shows is forgotten after this long.
pub const SEEK_FORGET_MS: u64 = 3000;
/// The rate VLC reports for a speed we asked for differs by its rounding at most this much.
const RATE_MATCH: f64 = 0.002;

/// What the backend has to do after an observation.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Event(PlayerEvent),
    /// The input is open: add the subtitles of the current item.
    AddSubtitles,
    /// The input went away in the middle (VLC's Stop button): open the item again.
    Reload,
    /// The item takes too long to open: make VLC stop trying.
    StopOpening,
    /// The item opened again: put it back where it was.
    Restore {
        position_ms: u64,
        paused: bool,
        speed: f64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Restore {
    position_ms: u64,
    paused: bool,
    /// The reload answers a seek of the caller, who waits for `Seeked`.
    report_seek: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    /// yt-dlp is finding the media of a link; VLC has nothing to open yet.
    Resolving,
    Loading {
        since_ms: u64,
        /// Since when VLC could try the item: it first closes the one before.
        free_ms: u64,
        /// Since when VLC plays it, not paused yet.
        playing_ms: Option<u64>,
        restore: Option<Restore>,
    },
    Open,
    Ended,
    Failed,
}

#[derive(Debug, Clone, Copy)]
struct PendingSeek {
    target_ms: u64,
    sent_ms: u64,
    /// Our own correction after a reload: the caller does not expect `Seeked`.
    internal: bool,
}

/// A seek VLC has shown but may not have carried out yet. It shows the target at once; when
/// the seek meets the end of a buffering, it then shows the old time again, through all the
/// buffering the seek takes, and only then where it plays on.
#[derive(Debug, Clone)]
struct Landing {
    target_ms: u64,
    shown_ms: u64,
    /// VLC's times from before this seek: those of the seeks it came on top of as well, with
    /// their targets.
    old_ms: Vec<u64>,
    /// VLC shows an old time again.
    undone: bool,
    /// Since when VLC shows it paused and with a full cache.
    still_since_ms: Option<u64>,
    /// Made in VLC, not by us.
    by_user: bool,
}

impl Landing {
    /// Whether an old time may still mean this seek.
    fn may_be_undone(&self, now_ms: u64) -> bool {
        self.undone || now_ms.saturating_sub(self.shown_ms) <= SEEK_UNDONE_MS
    }
}

#[derive(Debug, Clone)]
pub struct Tracker {
    phase: Phase,
    paused: bool,
    rate_ppm: u64,
    requested_speed: Option<f64>,
    /// A speed asked for while VLC had nothing open to set it on.
    held_speed: Option<f64>,
    /// VLC's time at its last step.
    raw_ms: u64,
    /// Position at `base_at_ms`; extrapolated from there while playing and no step is known.
    base_ms: u64,
    base_at_ms: u64,
    /// Steps since the last discontinuity: (when noticed, VLC's time). A step is noticed at
    /// the next poll, never before it happened, so the one predicting the furthest
    /// position was noticed soonest.
    steps: std::collections::VecDeque<(u64, u64)>,
    length_ms: Option<u64>,
    pending_seek: Option<PendingSeek>,
    landing: Option<Landing>,
    /// The pause state we set ourselves and VLC has not shown yet, with the time we set it.
    expected_pause: Option<(bool, u64)>,
    cache_low_since: Option<u64>,
    buffering: bool,
    last_reported: Option<u64>,
    /// The link went to VLC as it is, yt-dlp being missing: the likely reason it fails.
    without_ytdlp: bool,
}

impl Default for Tracker {
    fn default() -> Self {
        Tracker {
            phase: Phase::Idle,
            paused: true,
            rate_ppm: 1_000_000,
            requested_speed: None,
            held_speed: None,
            raw_ms: 0,
            base_ms: 0,
            base_at_ms: 0,
            steps: std::collections::VecDeque::new(),
            length_ms: None,
            pending_seek: None,
            landing: None,
            expected_pause: None,
            cache_low_since: None,
            buffering: false,
            last_reported: None,
            without_ytdlp: false,
        }
    }
}

impl Tracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// A link is being resolved before VLC gets it.
    pub fn resolving(&mut self) {
        let requested_speed = self.requested_speed;
        *self = Tracker { phase: Phase::Resolving, requested_speed, ..Tracker::default() };
    }

    /// Whether a link is being resolved: nothing of the item has been sent to VLC yet.
    pub fn is_resolving(&self) -> bool {
        self.phase == Phase::Resolving
    }

    /// The item cannot be played, for the given reason.
    pub fn fail(&mut self, message: String) -> Vec<Action> {
        self.phase = Phase::Failed;
        vec![Action::Event(PlayerEvent::LoadFailed { message })]
    }

    /// A new item was sent to VLC.
    pub fn load_sent(&mut self, now_ms: u64) {
        let requested_speed = self.requested_speed;
        *self = Tracker {
            phase: Phase::Loading {
                since_ms: now_ms,
                free_ms: now_ms,
                playing_ms: None,
                restore: None,
            },
            requested_speed,
            ..Tracker::default()
        };
    }

    /// The item just sent is a link yt-dlp could not resolve, as it is not installed.
    pub fn without_ytdlp(&mut self) {
        self.without_ytdlp = true;
    }

    /// VLC could not open what it got.
    fn cannot_open(&mut self) -> Vec<Action> {
        let message = if self.without_ytdlp {
            format!("VLC could not open the link. {}", crate::ytdl::MISSING)
        } else {
            "VLC could not open the media".into()
        };
        self.fail(message)
    }

    /// A seek was sent. Returns `true` when the item has ended and VLC has nothing open:
    /// the backend has to load the item again, and the tracker seeks once it is open.
    pub fn seek_sent(&mut self, target_ms: u64, now_ms: u64) -> bool {
        if self.phase == Phase::Ended {
            self.phase = Phase::Loading {
                since_ms: now_ms,
                free_ms: now_ms,
                playing_ms: None,
                restore: Some(Restore {
                    position_ms: target_ms,
                    paused: self.paused,
                    report_seek: true,
                }),
            };
            return true;
        }
        self.pending_seek = Some(PendingSeek { target_ms, sent_ms: now_ms, internal: false });
        false
    }

    pub fn speed_sent(&mut self, speed: f64) {
        self.requested_speed = Some(speed);
        self.held_speed = (self.phase != Phase::Open).then_some(speed);
    }

    /// The current position estimate.
    pub fn position_ms(&self, now_ms: u64) -> u64 {
        if self.paused || self.phase != Phase::Open {
            return self.base_ms;
        }
        if let Some(l) = self.landing.as_ref().filter(|l| l.undone) {
            return l.target_ms;
        }
        let rate = ppm_to_speed(self.rate_ppm);
        let latest = self.steps.back().map_or(self.base_at_ms, |&(at, _)| at);
        // Past the cap VLC is stuck (or a step is late): the estimate stops.
        let until = now_ms.min(latest + MAX_EXTRAPOLATE_MS);
        let from = |at: u64, ms: u64| ms + (until.saturating_sub(at) as f64 * rate).round() as u64;
        match self.steps.iter().map(|&(at, ms)| from(at, ms)).max() {
            Some(best) => best,
            None => from(self.base_at_ms, self.base_ms),
        }
    }

    pub fn observe(&mut self, now_ms: u64, status: Option<&Status>) -> Vec<Action> {
        match status {
            None => self.input_gone(now_ms),
            Some(s) => match s.state {
                InputState::Ended => self.input_gone(now_ms),
                InputState::Error => match self.phase {
                    Phase::Loading { .. } => self.cannot_open(),
                    _ => self.input_gone(now_ms),
                },
                InputState::Opening => self.still_opening(now_ms),
                InputState::Leaving => self.still_leaving(now_ms),
                InputState::Playing | InputState::Paused => self.input_open(now_ms, s),
            },
        }
    }

    /// VLC still closes the item before: it has not tried the new one.
    fn still_leaving(&mut self, now_ms: u64) -> Vec<Action> {
        if let Phase::Loading { free_ms, .. } = &mut self.phase {
            *free_ms = now_ms;
        }
        self.still_opening(now_ms)
    }

    fn still_opening(&mut self, now_ms: u64) -> Vec<Action> {
        match self.phase {
            Phase::Loading { since_ms, .. } if now_ms.saturating_sub(since_ms) >= OPEN_FAIL_MS => {
                let mut out = vec![Action::StopOpening];
                if self.without_ytdlp {
                    out.extend(self.cannot_open());
                } else {
                    let seconds = OPEN_FAIL_MS / 1000;
                    out.extend(self.fail(format!("VLC could not open the media in {seconds} s")));
                }
                out
            }
            _ => Vec::new(),
        }
    }

    fn input_gone(&mut self, now_ms: u64) -> Vec<Action> {
        match self.phase {
            Phase::Idle | Phase::Resolving | Phase::Ended | Phase::Failed => Vec::new(),
            Phase::Loading { free_ms, .. } => {
                if now_ms.saturating_sub(free_ms) >= LOAD_FAIL_MS {
                    self.cannot_open()
                } else {
                    Vec::new()
                }
            }
            Phase::Open => {
                let position_ms = self.position_ms(now_ms);
                let near_end = self.length_ms.is_none_or(|len| position_ms + END_WINDOW_MS >= len);
                if near_end {
                    self.base_ms = position_ms;
                    self.phase = Phase::Ended;
                    vec![Action::Event(PlayerEvent::Eof)]
                } else {
                    self.phase = Phase::Loading {
                        since_ms: now_ms,
                        free_ms: now_ms,
                        playing_ms: None,
                        restore: Some(Restore {
                            position_ms,
                            paused: self.paused,
                            report_seek: false,
                        }),
                    };
                    vec![Action::Reload]
                }
            }
        }
    }

    fn speed(&self) -> f64 {
        let reported = ppm_to_speed(self.rate_ppm);
        match self.requested_speed {
            Some(r) if (r - reported).abs() < RATE_MATCH => r,
            _ => reported,
        }
    }

    fn rebase(&mut self, position_ms: u64, now_ms: u64) {
        self.base_ms = position_ms;
        self.base_at_ms = now_ms;
        self.steps.clear();
    }

    fn step(&mut self, time_ms: u64, now_ms: u64) {
        let latest = self.steps.back().map_or(self.base_at_ms, |&(at, _)| at);
        // VLC stood still, or is behind what it said: what the steps before predict is over.
        if now_ms.saturating_sub(latest) > MAX_EXTRAPOLATE_MS || time_ms < self.raw_ms {
            self.rebase(time_ms, now_ms);
        }
        if self.steps.len() == STEP_WINDOW {
            self.steps.pop_front();
        }
        self.steps.push_back((now_ms, time_ms));
    }

    /// VLC shows the target of a seek; `raw_ms` is still its time from before.
    fn seek_shown(&mut self, target_ms: u64, now_ms: u64, by_user: bool) {
        let mut old_ms = self.landing.take().filter(|l| l.may_be_undone(now_ms)).map_or_else(
            Vec::new,
            |mut l| {
                l.old_ms.push(l.target_ms);
                l.old_ms
            },
        );
        old_ms.push(self.raw_ms);
        old_ms.drain(..old_ms.len().saturating_sub(TIMES_BEFORE_SEEK));
        self.landing = Some(Landing {
            target_ms,
            shown_ms: now_ms,
            old_ms,
            undone: false,
            still_since_ms: None,
            by_user,
        });
        self.raw_ms = target_ms;
        self.rebase(target_ms, now_ms);
    }

    /// VLC shows another time than before, not because of a seek of ours. Returns where
    /// its user jumped, if that is what it means.
    fn time_changed(&mut self, time_ms: u64, now_ms: u64) -> Option<u64> {
        if let Some(l) = &mut self.landing
            && l.may_be_undone(now_ms)
        {
            let to_target = time_ms.abs_diff(l.target_ms);
            let to_old = l.old_ms.iter().map(|old| time_ms.abs_diff(*old)).min();
            if to_old.is_some_and(|d| d <= USER_SEEK_MS && d < to_target) {
                l.undone = true;
                self.raw_ms = time_ms;
                return None;
            }
            let plays_on = time_ms.abs_diff(self.raw_ms) <= USER_SEEK_MS;
            if l.undone && (to_target <= SEEK_MATCH_MS || plays_on) {
                // It has landed, or it never will: VLC plays on where it was.
                let gave_up = to_target > SEEK_MATCH_MS && l.by_user;
                self.landing = None;
                self.raw_ms = time_ms;
                self.rebase(time_ms, now_ms);
                return gave_up.then_some(time_ms);
            }
            if to_target <= SEEK_MATCH_MS && time_ms > l.target_ms {
                self.landing = None;
            }
        } else {
            self.landing = None;
        }
        let far = if self.paused { PAUSED_JUMP_MS } else { USER_SEEK_MS };
        // A step late after a pause or a stall is near one of the two.
        if time_ms.abs_diff(self.raw_ms) > far && time_ms.abs_diff(self.position_ms(now_ms)) > far {
            self.seek_shown(time_ms, now_ms, true);
            return Some(time_ms);
        }
        if !self.paused {
            self.step(time_ms, now_ms);
        }
        self.raw_ms = time_ms;
        None
    }

    /// A paused VLC's time does not move, so an old time that stays is where it is: its
    /// user jumped back there, or it did not carry the seek out. Returns where, if the
    /// seek was the user's.
    fn settle_paused(&mut self, cache_full: bool, now_ms: u64) -> Option<u64> {
        let l = self.landing.as_mut().filter(|l| l.undone)?;
        if !self.paused || !cache_full {
            l.still_since_ms = None;
            return None;
        }
        if now_ms.saturating_sub(*l.still_since_ms.get_or_insert(now_ms)) < SEEK_SETTLED_MS {
            return None;
        }
        let by_user = l.by_user;
        self.landing = None;
        self.rebase(self.raw_ms, now_ms);
        by_user.then_some(self.raw_ms)
    }

    fn input_open(&mut self, now_ms: u64, s: &Status) -> Vec<Action> {
        let time_ms = s.time_us / 1000;
        let length_ms = (s.length_us > 0).then_some(s.length_us / 1000);
        let mut out = Vec::new();
        match self.phase {
            Phase::Idle | Phase::Resolving | Phase::Ended | Phase::Failed => return out,
            Phase::Loading { ref mut playing_ms, restore, .. } => {
                // Its own pause is still to come: a Play sent now would do nothing, and the
                // pause would then look like the user's.
                if s.state == InputState::Playing {
                    let since_ms = *playing_ms.get_or_insert(now_ms);
                    if now_ms.saturating_sub(since_ms) < START_PAUSE_MS {
                        return out;
                    }
                }
                self.phase = Phase::Open;
                self.paused = s.state == InputState::Paused;
                self.raw_ms = time_ms;
                self.rebase(time_ms, now_ms);
                self.length_ms = length_ms;
                match restore {
                    None => {
                        self.rate_ppm = s.rate_ppm;
                        // VLC opens an item paused and at normal speed, whatever it did
                        // with the one before.
                        out.push(Action::Event(PlayerEvent::Pause(self.paused)));
                        out.push(Action::Event(PlayerEvent::Speed(self.speed())));
                        let title = (!s.title.is_empty()).then(|| s.title.clone());
                        out.push(Action::Event(PlayerEvent::FileLoaded {
                            duration_ms: length_ms,
                            title,
                        }));
                        out.push(Action::AddSubtitles);
                    }
                    Some(r) => {
                        out.push(Action::AddSubtitles);
                        // The last speed reported stays: one that differs is told.
                        out.push(Action::Restore {
                            position_ms: r.position_ms,
                            paused: r.paused,
                            speed: self.held_speed.take().unwrap_or_else(|| self.speed()),
                        });
                        // VLC opens paused; the restore must not look like the user's doing.
                        self.paused = r.paused;
                        self.expected_pause = Some((r.paused, now_ms));
                        self.rebase(r.position_ms, now_ms);
                        self.pending_seek = Some(PendingSeek {
                            target_ms: r.position_ms,
                            sent_ms: now_ms,
                            internal: !r.report_seek,
                        });
                    }
                }
                return out;
            }
            Phase::Open => {}
        }
        if length_ms.is_some() {
            self.length_ms = length_ms;
        }

        if s.rate_ppm != self.rate_ppm {
            let position = self.position_ms(now_ms);
            self.rate_ppm = s.rate_ppm;
            self.rebase(position, now_ms);
            out.push(Action::Event(PlayerEvent::Speed(self.speed())));
        }

        let paused = s.state == InputState::Paused;
        if let Some((expected, since)) = self.expected_pause
            && (paused == expected || now_ms.saturating_sub(since) > SEEK_FORGET_MS)
        {
            self.expected_pause = None;
        }
        if paused != self.paused && self.expected_pause.is_none() {
            let position = self.position_ms(now_ms);
            self.paused = paused;
            self.rebase(position, now_ms);
            if paused {
                self.last_reported = Some(position);
                out.push(Action::Event(PlayerEvent::TimePos(position)));
            }
            out.push(Action::Event(PlayerEvent::Pause(paused)));
        }

        if let Some(seek) = self.pending_seek {
            if time_ms.abs_diff(seek.target_ms) <= SEEK_MATCH_MS {
                self.pending_seek = None;
                self.seek_shown(time_ms, now_ms, false);
                if !seek.internal {
                    out.push(Action::Event(PlayerEvent::Seeked { position_ms: time_ms }));
                }
            } else if now_ms.saturating_sub(seek.sent_ms) > SEEK_FORGET_MS {
                self.pending_seek = None;
            }
        }
        if self.pending_seek.is_none()
            && time_ms != self.raw_ms
            && let Some(position_ms) = self.time_changed(time_ms, now_ms)
        {
            out.push(Action::Event(PlayerEvent::Seeked { position_ms }));
        }
        if self.pending_seek.is_none()
            && let Some(position_ms) = self.settle_paused(s.cache_permille >= 1000, now_ms)
        {
            out.push(Action::Event(PlayerEvent::Seeked { position_ms }));
        }

        if s.cache_permille < 1000 {
            let since = *self.cache_low_since.get_or_insert(now_ms);
            if !self.buffering && now_ms.saturating_sub(since) >= BUFFERING_AFTER_MS {
                self.buffering = true;
                out.push(Action::Event(PlayerEvent::Buffering(true)));
            }
        } else {
            self.cache_low_since = None;
            if self.buffering {
                self.buffering = false;
                out.push(Action::Event(PlayerEvent::Buffering(false)));
            }
        }

        let position = self.position_ms(now_ms);
        if !self.paused || self.last_reported != Some(position) {
            self.last_reported = Some(position);
            out.push(Action::Event(PlayerEvent::TimePos(position)));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEN: u64 = 600_000;

    fn st(time_ms: u64, state: InputState) -> Status {
        Status {
            time_us: time_ms * 1000,
            length_us: LEN * 1000,
            state,
            rate_ppm: 1_000_000,
            cache_permille: 1000,
            title: "Episode 1".into(),
        }
    }

    fn playing(time_ms: u64) -> Status {
        st(time_ms, InputState::Playing)
    }

    fn paused(time_ms: u64) -> Status {
        st(time_ms, InputState::Paused)
    }

    fn events(actions: Vec<Action>) -> Vec<PlayerEvent> {
        actions
            .into_iter()
            .filter_map(|a| match a {
                Action::Event(e) => Some(e),
                _ => None,
            })
            .collect()
    }

    /// An item opened paused at 0 at time 1000, then playing from 2000.
    fn open_and_play() -> Tracker {
        let mut t = Tracker::new();
        t.load_sent(1000);
        t.observe(1000, Some(&paused(0)));
        t.observe(2000, Some(&playing(0)));
        t
    }

    #[test]
    fn opening_reports_how_the_player_stands_then_the_file() {
        let mut t = Tracker::new();
        t.load_sent(0);
        assert_eq!(t.observe(10, None), vec![]);
        assert_eq!(t.observe(40, Some(&st(0, InputState::Opening))), vec![]);
        assert_eq!(
            t.observe(70, Some(&paused(0))),
            vec![
                Action::Event(PlayerEvent::Pause(true)),
                Action::Event(PlayerEvent::Speed(1.0)),
                Action::Event(PlayerEvent::FileLoaded {
                    duration_ms: Some(LEN),
                    title: Some("Episode 1".into())
                }),
                Action::AddSubtitles,
            ]
        );
    }

    /// VLC plays an item for a moment before it pauses it as asked. A Play sent then would be
    /// lost, and the pause look like the user's.
    #[test]
    fn an_item_is_open_once_vlc_has_paused_it() {
        let mut t = Tracker::new();
        t.load_sent(0);
        assert_eq!(t.observe(40, Some(&playing(0))), vec![]);
        assert_eq!(t.observe(65, Some(&playing(0))), vec![]);
        let opened = events(t.observe(90, Some(&paused(0))));
        assert_eq!(opened[0], PlayerEvent::Pause(true));
        assert!(matches!(opened[2], PlayerEvent::FileLoaded { .. }), "{opened:?}");

        // Opened again for a seek after the end: played on only then, too.
        let mut t = open_and_play();
        t.observe(2100, Some(&playing(LEN - 100)));
        assert_eq!(events(t.observe(2200, None)), vec![PlayerEvent::Eof]);
        assert!(t.seek_sent(60_000, 3000));
        assert_eq!(t.observe(3040, Some(&playing(0))), vec![]);
        assert!(matches!(
            t.observe(3065, Some(&paused(0)))[..],
            [Action::AddSubtitles, Action::Restore { position_ms: 60_000, paused: false, .. }]
        ));
    }

    /// Something that cannot be paused, say.
    #[test]
    fn an_item_vlc_does_not_pause_is_open_after_a_while() {
        let mut t = Tracker::new();
        t.load_sent(0);
        t.observe(40, Some(&playing(0)));
        assert_eq!(t.observe(40 + START_PAUSE_MS - 1, Some(&playing(750))), vec![]);
        let opened = events(t.observe(40 + START_PAUSE_MS, Some(&playing(1000))));
        assert_eq!(opened[0], PlayerEvent::Pause(false));
        assert!(matches!(opened[2], PlayerEvent::FileLoaded { .. }), "{opened:?}");
    }

    /// A server that takes the connection and never answers: VLC goes on opening and
    /// says nothing, and the room would wait for this participant forever.
    #[test]
    fn media_that_stays_opening_fails_and_vlc_stops_trying() {
        let mut t = Tracker::new();
        t.load_sent(1000);
        let opening = st(0, InputState::Opening);
        assert_eq!(t.observe(1000 + OPEN_FAIL_MS - 1, Some(&opening)), vec![]);
        assert_eq!(
            t.observe(1000 + OPEN_FAIL_MS, Some(&opening)),
            vec![
                Action::StopOpening,
                Action::Event(PlayerEvent::LoadFailed {
                    message: "VLC could not open the media in 30 s".into()
                }),
            ]
        );
        assert_eq!(t.observe(1000 + OPEN_FAIL_MS + 300, Some(&opening)), vec![], "once");
        // The same after a reload (VLC's Stop button) whose media no longer opens.
        let mut t = open_and_play();
        assert_eq!(t.observe(3000, None), vec![Action::Reload]);
        assert_eq!(t.observe(3000 + OPEN_FAIL_MS - 1, Some(&opening)), vec![]);
        assert!(matches!(
            events(t.observe(3000 + OPEN_FAIL_MS, Some(&opening)))[..],
            [PlayerEvent::LoadFailed { .. }]
        ));
    }

    #[test]
    fn a_stream_without_length_has_no_duration() {
        let mut t = Tracker::new();
        t.load_sent(0);
        let s = Status { length_us: 0, title: String::new(), ..paused(0) };
        assert_eq!(
            events(t.observe(10, Some(&s))),
            vec![
                PlayerEvent::Pause(true),
                PlayerEvent::Speed(1.0),
                PlayerEvent::FileLoaded { duration_ms: None, title: None }
            ]
        );
    }

    #[test]
    fn time_is_extrapolated_between_steps_and_capped() {
        let mut t = open_and_play();
        assert_eq!(events(t.observe(2100, Some(&playing(0)))), vec![PlayerEvent::TimePos(100)]);
        // The step VLC reports at 2250 anchors the estimate.
        assert_eq!(events(t.observe(2260, Some(&playing(250)))), vec![PlayerEvent::TimePos(250)]);
        assert_eq!(events(t.observe(2400, Some(&playing(250)))), vec![PlayerEvent::TimePos(390)]);
        // No step for long: VLC is stuck, the estimate stops.
        assert_eq!(
            events(t.observe(5000, Some(&playing(250)))),
            vec![PlayerEvent::TimePos(250 + MAX_EXTRAPOLATE_MS)]
        );
    }

    #[test]
    fn late_noticed_steps_do_not_pull_the_estimate_back() {
        let mut t = open_and_play();
        // VLC steps every 250 ms from 2000 (exactly on time); polling notices them
        // 0..20 ms late.
        for (i, late) in [(1, 0), (2, 15), (3, 20), (4, 5), (5, 18)] {
            let step = 2000 + i * 250;
            t.observe(step + late, Some(&playing(i * 250)));
        }
        // The step at 3250 was noticed 18 ms late; the one at 2250 on time.
        assert_eq!(events(t.observe(3300, Some(&playing(1250)))), vec![PlayerEvent::TimePos(1300)]);
    }

    #[test]
    fn a_step_a_little_off_the_estimate_is_no_seek() {
        let mut t = open_and_play();
        t.observe(2500, Some(&playing(0)));
        assert_eq!(events(t.observe(2510, Some(&playing(400)))), vec![PlayerEvent::TimePos(400)]);
    }

    #[test]
    fn our_seek_is_reported_once_at_the_target() {
        let mut t = open_and_play();
        assert!(!t.seek_sent(30_000, 2100));
        assert_eq!(
            events(t.observe(2110, Some(&playing(30_000)))),
            vec![PlayerEvent::Seeked { position_ms: 30_000 }, PlayerEvent::TimePos(30_000)]
        );
        assert_eq!(
            events(t.observe(2400, Some(&playing(30_250)))),
            vec![PlayerEvent::TimePos(30_250)]
        );
    }

    #[test]
    fn a_jump_made_in_vlc_is_a_seek() {
        let mut t = open_and_play();
        assert_eq!(
            events(t.observe(2300, Some(&playing(90_000)))),
            vec![PlayerEvent::Seeked { position_ms: 90_000 }, PlayerEvent::TimePos(90_000)]
        );
    }

    /// The position comes first: whoever gets the pause takes the position it stopped at,
    /// not one carried on from an older report.
    #[test]
    fn a_pause_keeps_the_estimated_position_not_the_stale_step() {
        let mut t = open_and_play();
        t.observe(2250, Some(&playing(250)));
        // Paused at about 450 while VLC still says 250.
        assert_eq!(
            events(t.observe(2450, Some(&paused(250)))),
            vec![PlayerEvent::TimePos(450), PlayerEvent::Pause(true)]
        );
        assert_eq!(events(t.observe(2600, Some(&paused(250)))), vec![]);
        assert_eq!(
            events(t.observe(3000, Some(&playing(250)))),
            vec![PlayerEvent::Pause(false), PlayerEvent::TimePos(450)]
        );
        assert_eq!(events(t.observe(3100, Some(&playing(250)))), vec![PlayerEvent::TimePos(550)]);
    }

    fn seeked(events: &[PlayerEvent]) -> Vec<u64> {
        events
            .iter()
            .filter_map(|e| match e {
                PlayerEvent::Seeked { position_ms } => Some(*position_ms),
                _ => None,
            })
            .collect()
    }

    /// Feeds what VLC showed (when, its time, its cache) and gives back the events.
    fn feed(t: &mut Tracker, shown: &[(u64, u64, u64)]) -> Vec<PlayerEvent> {
        let mut out = Vec::new();
        for &(at, time_ms, cache_permille) in shown {
            out.extend(events(t.observe(at, Some(&Status { cache_permille, ..playing(time_ms) }))));
        }
        out
    }

    /// As VLC 3 does on a slow network: it shows the target at once, a moment later the time
    /// it had before, through all the buffering, and then where it plays on.
    const LANDS_LATE: [(u64, u64, u64); 6] = [
        (2210, 20_000, 1000),
        (2310, 300, 0),
        (5000, 300, 500),
        (7600, 300, 1000),
        (7750, 20_150, 1000),
        (8000, 20_400, 1000),
    ];

    #[test]
    fn the_old_time_shown_after_our_seek_is_no_jump_back() {
        let mut t = open_and_play();
        t.seek_sent(20_000, 2200);
        let events = feed(&mut t, &LANDS_LATE);
        assert_eq!(seeked(&events), [20_000], "{events:?}");
        let before = events.iter().any(|e| matches!(e, PlayerEvent::TimePos(ms) if *ms < 20_000));
        assert!(!before, "said to be back where it was: {events:?}");
        assert_eq!(events.last(), Some(&PlayerEvent::TimePos(20_400)));
    }

    #[test]
    fn the_old_time_shown_after_a_jump_made_in_vlc_is_no_jump_back() {
        let mut t = open_and_play();
        let events = feed(&mut t, &LANDS_LATE);
        assert_eq!(seeked(&events), [20_000], "{events:?}");
    }

    /// The old time of a seek is the target of the one before, if that one was still landing.
    #[test]
    fn a_seek_on_top_of_one_still_landing_is_no_jump_back_to_that_one() {
        let mut t = open_and_play();
        t.seek_sent(20_000, 2200);
        let mut out = feed(&mut t, &LANDS_LATE[..4]);
        t.seek_sent(40_000, 7650);
        out.extend(feed(&mut t, &[(7660, 40_000, 1000), (7740, 20_310, 1000)]));
        out.extend(feed(&mut t, &[(12_000, 20_310, 1000), (12_150, 40_150, 1000)]));
        assert_eq!(seeked(&out), [20_000, 40_000], "{out:?}");
        assert_eq!(out.last(), Some(&PlayerEvent::TimePos(40_150)));
    }

    /// A stream VLC cannot seek in plays on where it was: nobody jumped there, and the room
    /// must not go there either.
    #[test]
    fn a_seek_vlc_does_not_carry_out_is_told_as_a_position() {
        let mut t = open_and_play();
        t.seek_sent(20_000, 2200);
        let mut shown = vec![(2210, 20_000, 1000)];
        shown.extend((0..12).map(|i| (2310 + i * 250, 300 + i * 250, 1000)));
        let events = feed(&mut t, &shown);
        assert_eq!(seeked(&events), [20_000], "{events:?}");
        assert_eq!(events.last(), Some(&PlayerEvent::TimePos(300 + 11 * 250)));
    }

    /// Its time stands still while paused, so nothing else would ever tell the two apart.
    #[test]
    fn a_quick_jump_there_and_back_in_a_paused_vlc_is_two_seeks() {
        let mut t = open_and_play();
        t.observe(2100, Some(&paused(0)));
        let mut shown = vec![(3000, 10_000), (3400, 20_000)];
        shown.extend((0..20).map(|i| (3800 + i * 50, 10_000)));
        let mut out = Vec::new();
        for (at, time_ms) in shown {
            out.extend(events(t.observe(at, Some(&paused(time_ms)))));
        }
        assert_eq!(seeked(&out), [10_000, 20_000, 10_000], "{out:?}");
        assert_eq!(t.position_ms(4750), 10_000);
    }

    #[test]
    fn our_seek_undone_in_a_paused_vlc_is_told_as_a_position() {
        let mut t = open_and_play();
        t.observe(2100, Some(&paused(0)));
        t.seek_sent(20_000, 2200);
        let mut out = events(t.observe(2210, Some(&paused(20_000))));
        for i in 0..20 {
            out.extend(events(t.observe(2300 + i * 50, Some(&paused(0)))));
        }
        assert_eq!(seeked(&out), [20_000], "{out:?}");
        assert_eq!(out.last(), Some(&PlayerEvent::TimePos(0)));
    }

    #[test]
    fn a_seek_that_lands_late_in_a_paused_vlc_is_no_jump_back() {
        let mut t = open_and_play();
        t.observe(2100, Some(&paused(0)));
        t.seek_sent(20_000, 2200);
        let mut out = Vec::new();
        for (at, time_ms, cache_permille) in LANDS_LATE {
            let shown = Status { cache_permille, ..paused(time_ms) };
            out.extend(events(t.observe(at, Some(&shown))));
        }
        assert_eq!(seeked(&out), [20_000], "{out:?}");
    }

    #[test]
    fn a_jump_back_made_in_vlc_a_while_after_a_seek_is_a_seek() {
        let mut t = open_and_play();
        t.observe(2100, Some(&paused(0)));
        t.seek_sent(20_000, 2200);
        t.observe(2210, Some(&paused(20_000)));
        t.observe(4000, Some(&paused(20_000)));
        assert_eq!(seeked(&events(t.observe(4050, Some(&paused(0))))), [0]);
    }

    /// The last step of the playback may come after the pause.
    #[test]
    fn a_step_shown_after_the_pause_is_no_seek() {
        let mut t = open_and_play();
        t.observe(2250, Some(&playing(250)));
        t.observe(2560, Some(&paused(250)));
        let events = events(t.observe(2600, Some(&paused(580))));
        assert!(seeked(&events).is_empty(), "{events:?}");
    }

    #[test]
    fn playing_on_after_a_stall_is_no_seek() {
        for speed in [1, 2] {
            let mut t = Tracker::new();
            let at = |now: u64, time_ms: u64, cache_permille: u64| {
                let rate_ppm = speed * 1_000_000;
                (now, Status { rate_ppm, cache_permille, ..playing(time_ms * speed) })
            };
            t.load_sent(1000);
            t.observe(1000, Some(&paused(0)));
            let mut out = Vec::new();
            for i in 0..8 {
                let (now, s) = at(2000 + i * 250, i * 250, 1000);
                out.extend(events(t.observe(now, Some(&s))));
            }
            for i in 0..100 {
                let (now, s) = at(3800 + i * 50, 1750, 0);
                out.extend(events(t.observe(now, Some(&s))));
            }
            for i in 1..8 {
                let (now, s) = at(8800 + i * 250, 1750 + i * 250, 1000);
                out.extend(events(t.observe(now, Some(&s))));
            }
            assert!(seeked(&out).is_empty(), "at {speed}x: {out:?}");
            assert_eq!(out.last(), Some(&PlayerEvent::TimePos(3500 * speed)), "at {speed}x");
        }
    }

    #[test]
    fn a_jump_while_paused_is_a_seek() {
        let mut t = open_and_play();
        t.observe(2100, Some(&paused(0)));
        assert_eq!(
            events(t.observe(2200, Some(&paused(10_000)))),
            vec![PlayerEvent::Seeked { position_ms: 10_000 }, PlayerEvent::TimePos(10_000)]
        );
    }

    #[test]
    fn the_speed_we_asked_for_is_reported_despite_vlc_rounding() {
        let mut t = open_and_play();
        t.speed_sent(1.05);
        let s = Status { rate_ppm: 1_050_420, ..playing(0) };
        assert_eq!(
            events(t.observe(2100, Some(&s))),
            vec![PlayerEvent::Speed(1.05), PlayerEvent::TimePos(100)]
        );
        // A speed the user picks in VLC is reported as VLC has it.
        let s = Status { rate_ppm: 1_500_000, ..playing(0) };
        assert_eq!(
            events(t.observe(2200, Some(&s))),
            vec![PlayerEvent::Speed(1.5), PlayerEvent::TimePos(205)]
        );
    }

    #[test]
    fn a_link_being_resolved_is_no_load_failure_yet() {
        let mut t = Tracker::new();
        t.resolving();
        assert_eq!(t.observe(10_000, None), vec![]);
        t.load_sent(10_000);
        assert!(matches!(
            events(t.observe(10_050, Some(&paused(0))))[..],
            [.., PlayerEvent::FileLoaded { .. }]
        ));
    }

    #[test]
    fn a_link_that_cannot_be_resolved_fails_with_the_reason() {
        let mut t = Tracker::new();
        t.resolving();
        assert_eq!(
            events(t.fail("yt-dlp: Video unavailable".into())),
            vec![PlayerEvent::LoadFailed { message: "yt-dlp: Video unavailable".into() }]
        );
        assert_eq!(t.observe(5000, None), vec![]);
    }

    #[test]
    fn nothing_opened_for_a_while_is_a_load_failure() {
        let mut t = Tracker::new();
        t.load_sent(0);
        assert_eq!(t.observe(LOAD_FAIL_MS - 1, None), vec![]);
        assert_eq!(
            events(t.observe(LOAD_FAIL_MS, None)),
            vec![PlayerEvent::LoadFailed { message: "VLC could not open the media".into() }]
        );
        assert_eq!(t.observe(LOAD_FAIL_MS + 100, None), vec![]);
    }

    /// VLC may take seconds to close the item before (its decoder waits for the graphics
    /// driver): only then does it try the new one.
    #[test]
    fn an_item_is_not_given_up_while_vlc_still_closes_the_one_before() {
        let mut t = open_and_play();
        t.load_sent(3000);
        let leaving = st(500, InputState::Leaving);
        for now in (3000..=8000).step_by(25) {
            assert_eq!(t.observe(now, Some(&leaving)), vec![]);
        }
        assert_eq!(t.observe(8000 + LOAD_FAIL_MS - 1, None), vec![]);
        let mut opens = t.clone();
        assert!(matches!(
            events(opens.observe(8000 + LOAD_FAIL_MS, Some(&paused(0))))[..],
            [PlayerEvent::Pause(true), PlayerEvent::Speed(_), PlayerEvent::FileLoaded { .. }]
        ));
        assert!(matches!(
            events(t.observe(8000 + LOAD_FAIL_MS, None))[..],
            [PlayerEvent::LoadFailed { .. }]
        ));
    }

    #[test]
    fn a_vlc_that_never_closes_the_item_before_is_not_waited_for_without_end() {
        let mut t = open_and_play();
        t.load_sent(3000);
        let leaving = st(500, InputState::Leaving);
        assert_eq!(t.observe(3000 + OPEN_FAIL_MS - 1, Some(&leaving)), vec![]);
        assert!(matches!(
            events(t.observe(3000 + OPEN_FAIL_MS, Some(&leaving)))[..],
            [PlayerEvent::LoadFailed { .. }]
        ));
    }

    /// Without yt-dlp a link goes to VLC as it is; when VLC cannot open it either, the
    /// missing yt-dlp is the reason to tell.
    #[test]
    fn a_link_vlc_cannot_open_without_ytdlp_names_ytdlp() {
        let mut t = Tracker::new();
        t.load_sent(0);
        t.without_ytdlp();
        let [PlayerEvent::LoadFailed { message }] = &events(t.observe(LOAD_FAIL_MS, None))[..]
        else {
            panic!("no failure");
        };
        assert!(message.contains("yt-dlp is not installed"), "{message}");

        t.load_sent(0);
        let [PlayerEvent::LoadFailed { message }] =
            &events(t.observe(50, Some(&st(0, InputState::Error))))[..]
        else {
            panic!("no failure");
        };
        assert_eq!(message, "VLC could not open the media", "a new load forgets it");
    }

    #[test]
    fn the_input_going_away_at_the_end_is_eof() {
        let mut t = open_and_play();
        t.seek_sent(LEN - 1000, 2100);
        t.observe(2110, Some(&playing(LEN - 1000)));
        assert_eq!(
            events(t.observe(3000, Some(&st(LEN, InputState::Ended)))),
            vec![PlayerEvent::Eof]
        );
        assert_eq!(t.observe(3100, None), vec![]);
    }

    #[test]
    fn stop_in_the_middle_reopens_the_item_where_it_was() {
        let mut t = open_and_play();
        t.observe(2250, Some(&playing(250)));
        assert_eq!(t.observe(2300, None), vec![Action::Reload]);
        assert_eq!(t.observe(2400, None), vec![]);
        // VLC opens it paused at 0; the restore puts it back without any events.
        assert_eq!(
            t.observe(2500, Some(&paused(0))),
            vec![
                Action::AddSubtitles,
                Action::Restore { position_ms: 300, paused: false, speed: 1.0 }
            ]
        );
        assert_eq!(events(t.observe(2510, Some(&paused(300)))), vec![PlayerEvent::TimePos(300)]);
        assert_eq!(events(t.observe(2600, Some(&playing(300)))), vec![PlayerEvent::TimePos(390)]);
    }

    /// VLC opens every item at normal speed, one it had open before as well.
    #[test]
    fn an_item_opened_again_gets_its_speed_back() {
        let mut t = open_and_play();
        t.speed_sent(1.25);
        let fast = |time_ms| Status { rate_ppm: 1_250_000, ..playing(time_ms) };
        t.observe(2100, Some(&fast(0)));
        assert_eq!(t.observe(2300, None), vec![Action::Reload]);
        let restored = t.observe(2500, Some(&paused(0)));
        assert!(
            matches!(restored[..], [_, Action::Restore { speed, .. }] if speed == 1.25),
            "{restored:?}"
        );
        assert_eq!(events(t.observe(2510, Some(&fast(350)))), vec![PlayerEvent::TimePos(350)]);
    }

    #[test]
    fn a_seek_after_the_end_reopens_the_item_and_reports_the_seek() {
        let mut t = open_and_play();
        t.seek_sent(LEN - 500, 2100);
        t.observe(2110, Some(&playing(LEN - 500)));
        t.observe(2700, None);
        assert!(t.seek_sent(60_000, 3000));
        assert_eq!(
            t.observe(3200, Some(&paused(0))),
            vec![
                Action::AddSubtitles,
                Action::Restore { position_ms: 60_000, paused: false, speed: 1.0 }
            ]
        );
        assert_eq!(
            events(t.observe(3250, Some(&playing(60_000)))),
            vec![PlayerEvent::Seeked { position_ms: 60_000 }, PlayerEvent::TimePos(60_000)]
        );
    }

    #[test]
    fn short_cache_dips_are_not_buffering() {
        let mut t = open_and_play();
        let low = Status { cache_permille: 0, ..playing(0) };
        assert_eq!(events(t.observe(2100, Some(&low))), vec![PlayerEvent::TimePos(100)]);
        assert_eq!(events(t.observe(2200, Some(&playing(0)))), vec![PlayerEvent::TimePos(200)]);
        t.observe(3000, Some(&low));
        assert_eq!(
            events(t.observe(3000 + BUFFERING_AFTER_MS, Some(&low))),
            vec![PlayerEvent::Buffering(true), PlayerEvent::TimePos(750)]
        );
        assert_eq!(
            events(t.observe(3600, Some(&playing(1000)))),
            vec![PlayerEvent::Buffering(false), PlayerEvent::TimePos(1000)]
        );
    }
}

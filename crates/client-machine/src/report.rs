//! What the room is told about my player. It is worked out from the state after every
//! input and sent when it differs from the last one sent: nothing else has to remember to
//! tell the room anything. How the item arrives travels with the pings instead: it changes
//! all the time, and only its last value matters.

use sppy_proto::{ClientMsg, Delivery, PlayerReport, Report, Right, RunId, Source, Telemetry};

use crate::ClientMachine;
use crate::api::ConnState;
use crate::io::Effect;
use crate::item::{Media, Phase, Reserve, Step};
use crate::player::PlayerState;
use crate::status::AT_THE_END_MS;

/// All the room is told when the player could not open the item. Why is for me alone
/// ([`crate::api::Snapshot::broken`]): the words of the player and of yt-dlp can name files
/// on this machine.
const COULD_NOT_OPEN: &str = "The player could not open this video";

#[derive(Debug, Default)]
pub(crate) struct Reports {
    /// The start of an item that `ready` and the end my player reached are about.
    run: Option<RunId>,
    /// I pressed Ready.
    pub ready: bool,
    /// The last one sent on this connection.
    last: Option<Report>,
    /// What the pings were last given to tell.
    last_telemetry: Option<Telemetry>,
}

impl Media {
    fn report(&self) -> PlayerReport {
        match self.reserve {
            Reserve::Filling => PlayerReport::Loading,
            Reserve::Full => PlayerReport::Ready,
            Reserve::RanOut => PlayerReport::Stalled,
        }
    }
}

impl ClientMachine {
    /// The server may know nothing of me: tell it on this connection from the start. As a
    /// new participant I am in another run as well, whatever its number.
    pub(crate) fn reports_on_joined(&mut self, resumed: bool) {
        self.reports.last = None;
        if !resumed {
            self.reports.run = None;
        }
        self.reports_on_playback();
    }

    /// In a new run nobody is ready, and an end reached before is not one of this run. In
    /// any case the room forgot the drifts it knew: measured against the position before,
    /// they mean nothing.
    pub(crate) fn reports_on_playback(&mut self) {
        self.reports.last_telemetry = None;
        if let Some(m) = self.media_mut() {
            m.drift_ms = None;
        }
        let run = self.conn.playback.as_ref().map(|p| p.run);
        if self.reports.run == run {
            return;
        }
        self.reports.run = run;
        self.reports.ready = false;
        self.follow_on_new_run();
        if let Some(m) = self.media_mut() {
            m.ended_before = true;
        }
    }

    /// Whether my player stands at the end of the item, in this run. One that got there
    /// before and need not move for this run reports no other end.
    fn has_ended(&self, m: &Media) -> bool {
        let room_is_there =
            |at| self.target().is_some_and(|t| t.position_ms.saturating_add(AT_THE_END_MS) >= at);
        m.ended_at.is_some_and(|at| !m.ended_before || room_is_there(at))
    }

    /// My player as the room should know it; `None` without a current item.
    fn report(&self) -> Option<Report> {
        let playback = self.conn.playback.as_ref()?;
        let item_id = playback.item_id?;
        let phase = self.items.current.as_ref().filter(|c| c.id == item_id).map(|c| &c.phase);
        let player = match (&self.player.state, phase) {
            (PlayerState::None | PlayerState::ClosedByUser, _) => PlayerReport::Closed,
            (PlayerState::Open { .. }, Some(Phase::Following(m))) if self.has_ended(m) => {
                PlayerReport::Ended
            }
            // Not where the room waits for me yet.
            (PlayerState::Open { .. }, Some(Phase::Following(m)))
                if self.follow.playing_on() && m.report() == PlayerReport::Ready =>
            {
                PlayerReport::Stalled
            }
            (PlayerState::Open { .. }, Some(Phase::Following(m))) => m.report(),
            (PlayerState::Open { .. }, Some(Phase::Unable { message })) => {
                let message =
                    if self.broken().is_some() { COULD_NOT_OPEN } else { message.as_str() };
                PlayerReport::Failed { message: message.to_owned() }
            }
            (PlayerState::Open { .. } | PlayerState::Launching, _) => PlayerReport::Loading,
        };
        let mut report = Report {
            run: playback.run,
            player,
            ready: self.reports.ready,
            title: None,
            duration_ms: None,
        };
        // The server takes these only from whoever may control the room.
        if report.player.is_ready()
            && let (Some(me), Some(room), Some(m)) =
                (self.conn.me, &self.conn.room, self.loaded_media())
            && room.allows(me, Right::Control)
        {
            report.duration_ms = m.duration_ms;
            // A library file has its own title; the player names it after its address.
            let link = |i: &sppy_proto::Item| matches!(i.source, Source::Url { .. });
            if self.conn.item(item_id).is_some_and(link) {
                report.title = m.title.clone();
            }
        }
        Some(report)
    }

    /// How the current item arrives; `None` until that is known.
    fn telemetry(&self) -> Option<Telemetry> {
        let playback = self.conn.playback.as_ref()?;
        let current = self.items.current.as_ref().filter(|c| Some(c.id) == playback.item_id)?;
        let (delivery, drift_ms) = match &current.phase {
            Phase::Preparing(Step::Downloading { bytes, total }) => {
                (Delivery::Download { bytes: *bytes, total: *total }, None)
            }
            Phase::Opening(m) | Phase::Following(m) => (m.delivery.clone(), m.drift_ms),
            _ => return None,
        };
        let download_failed =
            delivery == Delivery::Stream && self.items.stream_fallback.contains(&current.id);
        Some(Telemetry { run: playback.run, delivery, download_failed, drift_ms })
    }

    /// After every input: tell the room, if there is anything new to tell.
    pub(crate) fn flush_report(&mut self) {
        // What is said while the connection is down would be about the past once it is back.
        if self.conn.state != ConnState::Connected {
            return;
        }
        let telemetry = self.telemetry();
        if self.reports.last_telemetry != telemetry {
            self.reports.last_telemetry = telemetry.clone();
            self.out.push(Effect::Telemetry(telemetry));
        }
        let Some(report) = self.report() else { return };
        if self.reports.last.as_ref() != Some(&report) {
            self.reports.last = Some(report.clone());
            self.send(ClientMsg::Report(report));
        }
    }
}

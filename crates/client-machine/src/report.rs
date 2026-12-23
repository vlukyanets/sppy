//! What the room is told about my player. It is worked out from the state after every
//! input and sent when it differs from the last one sent: nothing else has to remember to
//! tell the room anything.

use sppy_proto::{ClientMsg, PlayerReport, Report, Right, RunId, Source};

use crate::ClientMachine;
use crate::api::ConnState;
use crate::item::{Media, Phase, Reserve};
use crate::player::PlayerState;

#[derive(Debug, Default)]
pub(crate) struct Reports {
    /// The start of an item that `ready` and the end my player reached are about.
    run: Option<RunId>,
    /// I pressed Ready.
    pub ready: bool,
    /// The last one sent on this connection.
    last: Option<Report>,
}

impl Media {
    fn report(&self) -> PlayerReport {
        match self.reserve {
            _ if self.ended_at.is_some() => PlayerReport::Ended,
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

    /// In a new run nobody is ready, and nobody has reached the end.
    pub(crate) fn reports_on_playback(&mut self) {
        let run = self.conn.playback.as_ref().map(|p| p.run);
        if self.reports.run == run {
            return;
        }
        self.reports.run = run;
        self.reports.ready = false;
        if let Some(m) = self.media_mut() {
            m.ended_at = None;
        }
    }

    /// My player as the room should know it; `None` without a current item.
    fn report(&self) -> Option<Report> {
        let playback = self.conn.playback.as_ref()?;
        let item_id = playback.item_id?;
        let phase = self.items.current.as_ref().filter(|c| c.id == item_id).map(|c| &c.phase);
        let player = match (&self.player.state, phase) {
            (PlayerState::None | PlayerState::ClosedByUser, _) => PlayerReport::Closed,
            (PlayerState::Open { .. }, Some(Phase::Loaded(m))) => m.report(),
            (PlayerState::Open { .. }, Some(Phase::Failed { message })) => {
                PlayerReport::Failed { message: message.clone() }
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

    /// After every input: tell the room, if there is anything new to tell.
    pub(crate) fn flush_report(&mut self) {
        // What is said while the connection is down would be about the past once it is back.
        if self.conn.state != ConnState::Connected {
            return;
        }
        let Some(report) = self.report() else { return };
        if self.reports.last.as_ref() != Some(&report) {
            self.reports.last = Some(report.clone());
            self.send(ClientMsg::Report(report));
        }
    }
}

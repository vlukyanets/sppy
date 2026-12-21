//! Public interface of the client core: commands in, snapshots and events out.

pub use sppy_client_machine::api::*;
use sppy_player::PlayerLauncher;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::Instant;

use crate::config::ClientConfig;

pub struct ClientHandle {
    pub commands: mpsc::UnboundedSender<UiCommand>,
    pub state: watch::Receiver<Snapshot>,
    pub events: broadcast::Receiver<UiEvent>,
    events_tx: broadcast::Sender<UiEvent>,
    pub epoch: Instant,
}

/// The other ends of a [`ClientHandle::detached`] handle.
pub struct DetachedEnds {
    pub commands: mpsc::UnboundedReceiver<UiCommand>,
    pub state: watch::Sender<Snapshot>,
    pub events: broadcast::Sender<UiEvent>,
}

impl ClientHandle {
    /// A handle with no session behind it: whoever holds the ends reads the commands and
    /// sets the snapshot and events. For testing a UI without a server or a player.
    pub fn detached() -> (Self, DetachedEnds) {
        let (commands, cmd_rx) = mpsc::unbounded_channel();
        let (state_tx, state) = watch::channel(Snapshot::default());
        let (events_tx, events) = broadcast::channel(256);
        let handle = ClientHandle {
            commands,
            state,
            events,
            events_tx: events_tx.clone(),
            epoch: Instant::now(),
        };
        (handle, DetachedEnds { commands: cmd_rx, state: state_tx, events: events_tx })
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<UiEvent> {
        self.events_tx.subscribe()
    }

    /// Where the room should be right now (for progress display and tests).
    pub fn expected_position_ms(&self) -> Option<u64> {
        let s = self.state.borrow();
        let offset = s.server_offset_ms?;
        let now_local = u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX);
        let now_server = now_local.saturating_add_signed(offset);
        Some(s.playback.as_ref()?.expected_position_ms(now_server))
    }
}

/// Start the client core. The player is launched once connected.
pub fn spawn_client<L: PlayerLauncher>(config: ClientConfig, launcher: L) -> ClientHandle {
    let (commands, cmd_rx) = mpsc::unbounded_channel();
    let mut initial = Snapshot::default();
    initial.local.mode = config.mode;
    let (state_tx, state) = watch::channel(initial);
    let (events_tx, events) = broadcast::channel(256);
    let epoch = Instant::now();
    let session =
        crate::session::Session::new(config, launcher, epoch, state_tx, events_tx.clone());
    tokio::spawn(session.run(cmd_rx));
    ClientHandle { commands, state, events, events_tx, epoch }
}

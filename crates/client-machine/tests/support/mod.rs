#![allow(dead_code)]
//! Drives a client machine with scripted inputs; time is a number.

use std::path::PathBuf;

use sppy_client_machine::ClientMachine;
use sppy_client_machine::api::{DeliveryMode, Snapshot, UiCommand};
use sppy_client_machine::io::{ConnInput, Effect, Input, MachineSettings, PlayerInput};
use sppy_player_types::{Capabilities, PlayerCmd, PlayerEvent, TrackLanguages};
use sppy_proto::*;

pub const ME: ParticipantId = ParticipantId(1);
pub const OTHER: ParticipantId = ParticipantId(2);
pub const RELAY: &str = "http://127.0.0.1:9/relay";
pub const INVITE: &str = "sppys://example.invalid:4433/invitetoken#pin";

pub fn settings() -> MachineSettings {
    MachineSettings {
        nickname: "me".into(),
        mode: DeliveryMode::Preload,
        prefetch_next: true,
        cache_dir: PathBuf::from("/cache"),
        cache_limit_bytes: 20 << 30,
        identify_wait_ms: 3_000,
        sync: sppy_sync::SyncParams::default(),
        catch_up: sppy_sync::CatchUp::default(),
        offset_ms: 0,
        languages: TrackLanguages::default(),
        trusted_sites: vec!["example.invalid".into()],
    }
}

pub fn caps() -> Capabilities {
    Capabilities { speed: true, sub_add: true, osd: true, cache_ahead: true }
}

pub struct Harness {
    pub m: ClientMachine,
    pub now: u64,
}

impl Harness {
    pub fn new() -> Self {
        Self::with(settings())
    }

    pub fn with(settings: MachineSettings) -> Self {
        Harness { m: ClientMachine::new(settings), now: 1_000 }
    }

    pub fn at(&mut self, ms: u64) -> &mut Self {
        self.now = ms;
        self
    }

    pub fn later(&mut self, ms: u64) -> &mut Self {
        self.now += ms;
        self
    }

    pub fn input(&mut self, input: Input) -> Vec<Effect> {
        self.m.handle(self.now, input)
    }

    pub fn ui(&mut self, c: UiCommand) -> Vec<Effect> {
        self.input(Input::Ui(c))
    }

    pub fn conn(&mut self, c: ConnInput) -> Vec<Effect> {
        self.input(Input::Conn(c))
    }

    pub fn msg(&mut self, m: ServerMsg) -> Vec<Effect> {
        self.conn(ConnInput::Message(m))
    }

    pub fn player(&mut self, p: PlayerInput) -> Vec<Effect> {
        self.input(Input::Player(p))
    }

    pub fn event(&mut self, e: PlayerEvent) -> Vec<Effect> {
        self.player(PlayerInput::Event(e))
    }

    pub fn snap(&self) -> Snapshot {
        self.m.snapshot(self.now)
    }

    /// Connect with an invite, the relay up; the effects of the welcome.
    pub fn connected(&mut self, welcome: Welcome) -> Vec<Effect> {
        self.ui(UiCommand::Connect { address: INVITE.into(), nickname: "me".into() });
        self.input(Input::Relay(Ok(RELAY.into())));
        self.input(Input::Clock(Some(0)));
        self.conn(ConnInput::Connected { welcome, resumed: false })
    }

    /// Connected, with an open player.
    pub fn joined_with_player(&mut self, welcome: Welcome) -> Vec<Effect> {
        let mut effects = self.connected(welcome);
        effects.extend(self.player(PlayerInput::Launched { capabilities: caps() }));
        effects
    }
}

pub fn participant(id: ParticipantId, nickname: &str, is_host: bool) -> Participant {
    Participant {
        id,
        nickname: nickname.into(),
        is_host,
        can_control: true,
        waited_for: true,
        connected: true,
        status: PlayerReport::Loading,
        ready: false,
    }
}

pub fn room() -> RoomState {
    RoomState {
        room_id: RoomId::main(),
        participants: vec![participant(ME, "me", false), participant(OTHER, "bob", true)],
        control_mode: ControlMode::Everyone,
        lag_policy: LagPolicy::default(),
        ready_check: false,
        repeat: Default::default(),
        settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
    }
}

pub fn fp(n: u8) -> Fingerprint {
    Fingerprint { size: 1_000 + u64::from(n), hash: format!("hash{n}") }
}

pub fn file_item(id: u64, fingerprint: Option<Fingerprint>) -> Item {
    Item {
        item_id: ItemId(id),
        source: Source::File { file_id: FileId(format!("{id:016x}")) },
        title: format!("Movie {id}"),
        duration_ms: None,
        fingerprint,
        subtitles: Vec::new(),
        added_by: OTHER,
        watched: false,
    }
}

pub fn url_item(id: u64, url: &str, added_by: ParticipantId) -> Item {
    Item {
        item_id: ItemId(id),
        source: Source::Url { url: url.into() },
        title: url.into(),
        duration_ms: None,
        fingerprint: None,
        subtitles: Vec::new(),
        added_by,
        watched: false,
    }
}

pub fn file_id(item: &Item) -> FileId {
    match &item.source {
        Source::File { file_id } => file_id.clone(),
        Source::Url { .. } => panic!("not a file"),
    }
}

pub fn playback(
    item: Option<u64>,
    position_ms: u64,
    at_server_ms: u64,
    paused: bool,
) -> PlaybackState {
    PlaybackState {
        run: RunId(item.unwrap_or(0)),
        item_id: item.map(ItemId),
        stage: match item {
            None => Stage::Empty,
            Some(_) if paused => Stage::Paused,
            Some(_) => Stage::Playing,
        },
        position_ms,
        at_server_ms,
        speed: 1.0,
        cause: None,
    }
}

pub fn welcome(playlist: Vec<Item>, playback: PlaybackState) -> Welcome {
    Welcome {
        participant_id: ME,
        session_token: "session".into(),
        room: room(),
        playlist,
        playback,
        chat_history: Vec::new(),
        motd: None,
    }
}

pub fn empty_welcome() -> Welcome {
    welcome(Vec::new(), playback(None, 0, 0, true))
}

/// What the pings are given to tell, in order; `None` where something is taken back.
pub fn telemetry(effects: &[Effect]) -> Vec<Option<Telemetry>> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Telemetry(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

pub fn sent(effects: &[Effect]) -> Vec<ClientMsg> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Send(m) => Some(m.clone()),
            _ => None,
        })
        .collect()
}

pub fn player_cmds(effects: &[Effect]) -> Vec<PlayerCmd> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Player(c) => Some(c.clone()),
            _ => None,
        })
        .collect()
}

pub fn reports(effects: &[Effect]) -> Vec<Report> {
    sent(effects)
        .into_iter()
        .filter_map(|m| match m {
            ClientMsg::Report(r) => Some(r),
            _ => None,
        })
        .collect()
}

/// All the room is told of why: the player's own words can name files on this machine.
pub fn could_not_open() -> PlayerReport {
    PlayerReport::Failed { message: "The player could not open this video".into() }
}

/// What the room is told of my player.
pub fn statuses(effects: &[Effect]) -> Vec<PlayerReport> {
    reports(effects).into_iter().map(|r| r.player).collect()
}

pub fn emitted(effects: &[Effect]) -> Vec<sppy_client_machine::api::UiEvent> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Emit(ev) => Some(ev.clone()),
            _ => None,
        })
        .collect()
}

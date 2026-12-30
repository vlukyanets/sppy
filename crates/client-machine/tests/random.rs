//! Random input sequences: whatever arrives in whatever order, the machine keeps its
//! invariants. A failing seed is printed; replay it with `SEED=<n>`.

mod support;

use std::collections::HashSet;
use std::path::PathBuf;

use sppy_client_machine::api::{ConnState, DeliveryMode, UiCommand};
use sppy_client_machine::io::{
    ConnInput, DownloadInput, Effect, Input, Located, PlayerInput, Priority, Purpose,
};
use sppy_common::weblink::WebLink;
use sppy_player_types::{PlayerCmd, PlayerEvent};
use sppy_proto::*;
use support::*;

const SEEDS: u64 = 200;
const STEPS: usize = 400;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self) -> bool {
        self.next() & 1 == 0
    }

    fn pick<T: Clone>(&mut self, of: &[T]) -> T {
        of[self.below(of.len() as u64) as usize].clone()
    }
}

/// A library file with a fingerprint, one without, and a link to a site not trusted.
fn items() -> Vec<Item> {
    let mut link = url_item(3, "https://untrusted.invalid/v", OTHER);
    link.item_id = ItemId(3);
    vec![file_item(1, Some(fp(1))), file_item(2, None), link]
}

fn file_ids() -> Vec<FileId> {
    items().iter().filter(|i| matches!(i.source, Source::File { .. })).map(file_id).collect()
}

fn relay(connection: u64) -> String {
    format!("http://127.0.0.1:9/r{connection}x")
}

fn some_item(rng: &mut Rng) -> ItemId {
    // 4 is not in any playlist.
    ItemId(1 + rng.below(4))
}

fn some_playback(rng: &mut Rng, now: u64) -> PlaybackState {
    let item = if rng.below(5) == 0 { None } else { Some(some_item(rng).0) };
    let mut p =
        playback(item, rng.below(120_000), now.saturating_sub(rng.below(3_000)), rng.chance());
    if let Some(id) = p.item_id {
        // The same item may start again.
        p.run = RunId(id.0 * 10 + rng.below(2));
    }
    if p.item_id.is_some() && rng.below(4) == 0 {
        let then_play = p.wants_to_play();
        // For the start, or for whoever stalled or is behind: me as well.
        let (reason, waiting_for) = match rng.below(3) {
            0 => (WaitReason::ItemStart, vec![OTHER]),
            1 => (WaitReason::Stalled, vec![ME]),
            _ => (WaitReason::Stalled, vec![ME, OTHER]),
        };
        p.stage = Stage::Waiting(Wait { reason, waiting_for, then_play });
    }
    p
}

fn some_room(rng: &mut Rng) -> RoomState {
    let lag_policy = rng.pick(&[LagPolicy::FollowSlowest, LagPolicy::CatchUpAlone]);
    let mut r = RoomState { lag_policy, ..room() };
    for p in &mut r.participants {
        p.status = rng.pick(&[PlayerReport::Ready, PlayerReport::Ready, PlayerReport::Stalled]);
    }
    r
}

fn some_playlist(rng: &mut Rng) -> Vec<Item> {
    items().into_iter().filter(|_| rng.below(4) != 0).collect()
}

fn some_cmd(rng: &mut Rng) -> PlayerCmd {
    match rng.below(5) {
        0 => PlayerCmd::Play,
        1 => PlayerCmd::Pause,
        2 => PlayerCmd::Seek(rng.below(120_000)),
        3 => PlayerCmd::SetSpeed(1.05),
        _ => PlayerCmd::Load {
            media: sppy_player_types::MediaSource::Path("/x".into()),
            subtitles: Vec::new(),
        },
    }
}

fn some_event(rng: &mut Rng) -> PlayerEvent {
    match rng.below(10) {
        0 | 1 => PlayerEvent::TimePos(rng.below(120_000)),
        2 => PlayerEvent::Pause(rng.chance()),
        3 => PlayerEvent::Seeked { position_ms: rng.below(120_000) },
        4 => PlayerEvent::Speed(rng.pick(&[1.0, 1.05, 2.0])),
        5 => PlayerEvent::FileLoaded { duration_ms: Some(120_000), title: None },
        6 => PlayerEvent::Buffering(rng.chance()),
        7 => PlayerEvent::CacheAhead { ms: rng.below(30_000), eof: rng.chance() },
        8 => PlayerEvent::Eof,
        _ => PlayerEvent::LoadFailed { message: "x".into() },
    }
}

/// How often the deeper states were reached over all seeds: a generator that stops
/// reaching them would make the test pass without testing anything.
#[derive(Default, Debug)]
struct Reached {
    loads: u32,
    current_downloads: u32,
    positions: u32,
    corrections: u32,
    room_requests: u32,
    asked_links: u32,
    /// Steps while the room had stopped for a laggard: me.
    stops_for_me: u32,
}

impl Reached {
    fn count(&mut self, h: &Harness, effects: &[Effect]) {
        for e in effects {
            match e {
                Effect::Player(PlayerCmd::Load { .. }) => self.loads += 1,
                Effect::Player(PlayerCmd::Seek(_) | PlayerCmd::SetSpeed(_)) => {
                    self.corrections += 1
                }
                Effect::Download { priority: Priority::Current, .. } => self.current_downloads += 1,
                Effect::Send(
                    ClientMsg::Command { action: Action::Pause { .. }, .. }
                    | ClientMsg::Command { action: Action::Seek { .. }, .. },
                ) => self.room_requests += 1,
                _ => {}
            }
        }
        let snap = h.snap();
        if snap.player_position_ms.is_some() {
            self.positions += 1;
        }
        if snap.link_question.is_some() {
            self.asked_links += 1;
        }
        if snap.laggards.contains(&ME) {
            self.stops_for_me += 1;
        }
    }
}

/// The driver's view: what it was asked to do and has not finished.
#[derive(Default)]
struct World {
    /// Connections made so far; the relay of the last one is the only one in use.
    connection: u64,
    /// Files being downloaded for the current item.
    current_downloads: HashSet<FileId>,
    /// The last report on this connection.
    last_report: Option<Report>,
    /// Answers the drivers owe the machine.
    pending: Vec<Input>,
    /// Downloads take long: their ends come seldom.
    slow: Vec<Input>,
}

/// Noise: what can come at any time, rarer the more it undoes.
fn noise(rng: &mut Rng, h: &mut Harness) -> Input {
    let now = h.now;
    match rng.below(100) {
        0 => Input::Ui(UiCommand::Connect { address: INVITE.into(), nickname: "me".into() }),
        1 => Input::Ui(UiCommand::Disconnect),
        2 => Input::Conn(ConnInput::Disconnected { reason: "x".into() }),
        3 => Input::Player(PlayerInput::Gone { code: rng.pick(&[Some(0), Some(1), None]) }),
        4 => Input::Player(PlayerInput::CommandFailed {
            cmd: some_cmd(rng),
            timed_out: rng.below(3) == 0,
            message: "x".into(),
        }),
        5..=9 => Input::Conn(ConnInput::Message(ServerMsg::Playback(some_playback(rng, now)))),
        10..=11 => {
            Input::Conn(ConnInput::Message(ServerMsg::Playlist { items: some_playlist(rng) }))
        }
        12 => Input::Conn(ConnInput::Message(ServerMsg::Room(some_room(rng)))),
        13..=17 => Input::Ui(match rng.below(4) {
            0 => UiCommand::Play,
            1 => UiCommand::Pause,
            2 => UiCommand::Seek(rng.below(120_000)),
            _ => UiCommand::PlaylistSelect(some_item(rng)),
        }),
        18 => Input::Ui(UiCommand::ChooseLocalFile {
            item_id: some_item(rng),
            path: PathBuf::from("/films/chosen.mkv"),
        }),
        19..=20 => Input::Ui(if rng.chance() {
            let url = "https://untrusted.invalid/v";
            UiCommand::AllowLink(WebLink::parse(url).expect("a link"))
        } else {
            UiCommand::SkipLink(ItemId(3))
        }),
        21..=32 => Input::Player(PlayerInput::Event(some_event(rng))),
        33 => {
            let file_id = rng.pick(&file_ids());
            Input::Download(match rng.below(3) {
                0 => DownloadInput::Progress { file_id, bytes: 10, total: 100 },
                1 => DownloadInput::Done { file_id },
                _ => DownloadInput::Failed { file_id, attempts: 3 },
            })
        }
        34 => Input::Located {
            item_id: some_item(rng),
            purpose: if rng.chance() { Purpose::Current } else { Purpose::Next },
            found: some_located(rng),
            epoch: h.m.epoch(),
        },
        35 => Input::SubtitlesFetched { item_id: some_item(rng), epoch: h.m.epoch() },
        36 => Input::LocalScanned { files: rng.below(3) as usize },
        37 => Input::Ui(match rng.below(3) {
            0 => UiCommand::OpenPlayer,
            1 => UiCommand::RestartPlayer,
            _ => UiCommand::SetMode(rng.pick(&[DeliveryMode::Stream, DeliveryMode::Preload])),
        }),
        38 => Input::Clock(Some(rng.below(2_000) as i64 - 1_000)),
        // Back in the same session, the room is where it went on to meanwhile.
        40..=49 if matches!(h.snap().connection, ConnState::Reconnecting { .. }) => {
            let room = some_room(rng);
            let welcome = Welcome { room, ..welcome(some_playlist(rng), some_playback(rng, now)) };
            Input::Conn(ConnInput::Connected { welcome, resumed: true })
        }
        _ => {
            h.later(rng.below(2_000));
            Input::Tick
        }
    }
}

fn some_located(rng: &mut Rng) -> Located {
    Located {
        local: (rng.below(3) == 0).then(|| PathBuf::from("/films/a.mkv")),
        cached: (rng.below(3) == 0).then(|| PathBuf::from("/cache/a.mkv")),
        subtitles_present: Vec::new(),
    }
}

/// The answers the drivers would give to what the machine asked, delivered later in any
/// order (some never: a driver may fail in its own way).
fn answers(rng: &mut Rng, h: &Harness, w: &mut World, effects: &[Effect]) {
    for e in effects {
        let answer: Vec<Input> = match e {
            Effect::Connect { .. } => {
                w.connection += 1;
                w.pending.retain(|i| !matches!(i, Input::Conn(_) | Input::Relay(_)));
                vec![
                    Input::Relay(Ok(relay(w.connection))),
                    Input::Clock(Some(0)),
                    Input::Conn(ConnInput::Connected {
                        welcome: welcome(some_playlist(rng), some_playback(rng, h.now)),
                        resumed: false,
                    }),
                ]
            }
            Effect::Disconnect => {
                w.pending.retain(|i| !matches!(i, Input::Conn(_) | Input::Relay(_)));
                vec![]
            }
            Effect::LaunchPlayer => vec![Input::Player(if rng.below(6) == 0 {
                PlayerInput::LaunchFailed { not_installed: None, message: "x".into() }
            } else {
                PlayerInput::Launched { capabilities: caps() }
            })],
            Effect::Player(cmd) => {
                let ev = match cmd {
                    PlayerCmd::Load { .. } if rng.below(8) == 0 => {
                        PlayerEvent::LoadFailed { message: "x".into() }
                    }
                    PlayerCmd::Load { .. } => {
                        PlayerEvent::FileLoaded { duration_ms: Some(120_000), title: None }
                    }
                    PlayerCmd::Play => PlayerEvent::Pause(false),
                    PlayerCmd::Pause => PlayerEvent::Pause(true),
                    PlayerCmd::Seek(p) => PlayerEvent::Seeked { position_ms: *p },
                    PlayerCmd::SetSpeed(s) => PlayerEvent::Speed(*s),
                    PlayerCmd::SetTrackLanguages(_) | PlayerCmd::Osd { .. } => continue,
                };
                vec![Input::Player(PlayerInput::Event(ev))]
            }
            Effect::Locate { item_id, purpose, epoch, .. } => {
                vec![Input::Located {
                    item_id: *item_id,
                    purpose: *purpose,
                    found: some_located(rng),
                    epoch: *epoch,
                }]
            }
            Effect::Download { job, .. } => {
                let file_id = job.file_id.clone();
                let end = if rng.below(4) == 0 {
                    DownloadInput::Failed { file_id: file_id.clone(), attempts: 3 }
                } else {
                    DownloadInput::Done { file_id: file_id.clone() }
                };
                w.slow.push(Input::Download(end));
                vec![Input::Download(DownloadInput::Progress { file_id, bytes: 10, total: 100 })]
            }
            Effect::Fingerprint { item_id, path, epoch } => vec![Input::Fingerprinted {
                epoch: *epoch,
                item_id: *item_id,
                path: path.clone(),
                result: match rng.below(3) {
                    0 => Ok(fp(item_id.0 as u8)),
                    1 => Ok(fp(9)),
                    _ => Err("x".into()),
                },
            }],
            Effect::FetchSubtitles { item_id, epoch, .. } => {
                vec![Input::SubtitlesFetched { item_id: *item_id, epoch: *epoch }]
            }
            Effect::ScanLocal(_) => vec![Input::LocalScanned { files: rng.below(3) as usize }],
            _ => vec![],
        };
        w.pending.extend(answer.into_iter().filter(|_| rng.below(20) != 0));
    }
}

fn next_input(rng: &mut Rng, h: &mut Harness, w: &mut World) -> Input {
    if !w.slow.is_empty() && rng.below(40) == 0 {
        return w.slow.remove(0);
    }
    if !w.pending.is_empty() && rng.below(3) != 0 {
        // Mostly the oldest answer; sometimes one that overtook it.
        let i = if rng.below(4) == 0 { rng.below(w.pending.len() as u64) as usize } else { 0 };
        return w.pending.remove(i);
    }
    noise(rng, h)
}

/// What must hold after every step; `Err` says what broke.
fn check(h: &Harness, w: &mut World, input: &Input, effects: &[Effect]) -> Result<(), String> {
    let snap = h.snap();
    if matches!(input, Input::Conn(ConnInput::Connected { .. })) {
        w.last_report = None;
    }
    for e in effects {
        match e {
            // (a) the current item's download is one file at a time: a new one only after
            // the last one was cancelled or ended (the same file again is harmless).
            Effect::Download { job, priority: Priority::Current } => {
                if w.current_downloads.iter().any(|f| *f != job.file_id) {
                    return Err(format!("a second current download: {job:?}"));
                }
                w.current_downloads.insert(job.file_id.clone());
            }
            Effect::CancelDownload(f) => {
                w.current_downloads.remove(f);
            }
            // (b) the player is asked only while it is open.
            Effect::Player(cmd) if !snap.player_open => {
                return Err(format!("{cmd:?} to a player that is not open"));
            }
            // (d) a report is about the run the room is in, and says something new.
            Effect::Send(ClientMsg::Report(report)) => {
                let run = snap.playback.as_ref().map(|p| p.run);
                if Some(report.run) != run {
                    return Err(format!("{report:?}, the room is in {run:?}"));
                }
                if w.last_report.replace(report.clone()).as_ref() == Some(report) {
                    return Err(format!("said twice: {report:?}"));
                }
            }
            // ... and so is what the pings tell.
            Effect::Telemetry(Some(t)) if snap.playback.as_ref().map(|p| p.run) != Some(t.run) => {
                return Err(format!("{t:?} in another run"));
            }
            _ => {}
        }
        // (e) nothing goes to the relay of an earlier connection.
        let text = format!("{e:?}");
        if let Some(old) = (1..w.connection).find(|n| text.contains(&relay(*n))) {
            return Err(format!("the relay of connection {old} in {e:?}"));
        }
    }
    if let Input::Download(
        DownloadInput::Done { file_id } | DownloadInput::Failed { file_id, .. },
    ) = input
    {
        w.current_downloads.remove(file_id);
    }
    if matches!(input, Input::Ui(UiCommand::Disconnect | UiCommand::Connect { .. })) {
        w.current_downloads.clear();
    }
    // (c) a position only for an item in an open player.
    if snap.player_position_ms.is_some() && !(snap.player_open && snap.playback.is_some()) {
        return Err("a position without a loaded item".into());
    }
    // (f) nobody is catching up unless the room waits for them.
    let waited = snap.playback.as_ref().and_then(|p| p.wait());
    if !snap.laggards.iter().all(|p| waited.is_some_and(|w| w.waiting_for.contains(p))) {
        return Err(format!("{:?} are catching up, the wait is {waited:?}", snap.laggards));
    }
    Ok(())
}

fn run(seed: u64, reached: &mut Reached) -> Result<(), String> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut h = Harness::new();
    let mut w = World::default();
    // Start where the app starts: connecting, with the folders being scanned.
    w.pending.push(Input::Ui(UiCommand::Connect { address: INVITE.into(), nickname: "me".into() }));
    for step in 0..STEPS {
        let input = next_input(&mut rng, &mut h, &mut w);
        let effects = h.input(input.clone());
        reached.count(&h, &effects);
        check(&h, &mut w, &input, &effects)
            .map_err(|e| format!("seed {seed}, step {step}, after {input:?}: {e}"))?;
        answers(&mut rng, &h, &mut w, &effects);
    }
    Ok(())
}

#[test]
fn random_inputs_keep_the_invariants() {
    let seeds: Vec<u64> = match std::env::var("SEED") {
        Ok(s) => vec![s.parse().expect("SEED is a number")],
        Err(_) => (1..=SEEDS).collect(),
    };
    let all = seeds.len() > 1;
    let mut reached = Reached::default();
    for seed in seeds {
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(seed, &mut reached)));
        match result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => panic!("{e}"),
            Err(_) => panic!("seed {seed} panicked"),
        }
    }
    eprintln!("{reached:?}");
    if all {
        let r = &reached;
        let least = [
            r.loads,
            r.current_downloads,
            r.positions,
            r.corrections,
            r.room_requests,
            r.asked_links,
            r.stops_for_me,
        ];
        assert!(least.iter().all(|n| *n >= 20), "the inputs rarely get far: {reached:?}");
    }
}

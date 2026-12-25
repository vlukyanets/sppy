//! Random requests from a guest without control rights: whatever it sends, the room stays
//! what those in control made it. A failing seed is printed; replay it with `SEED=<n>`.

use sppy_proto::*;

use super::tests::{add, config, file_info, host, join};
use super::*;

const SEEDS: u64 = 200;
const STEPS: usize = 400;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Mostly about the current run.
fn some_report(rng: &mut Rng, r: &Room) -> ClientMsg {
    let player = match rng.below(9) {
        0 => PlayerReport::Loading,
        1 => PlayerReport::Stalled,
        2 => PlayerReport::Failed { message: "x".into() },
        3 => PlayerReport::Closed,
        4 | 5 => PlayerReport::Ended,
        _ => PlayerReport::Ready,
    };
    ClientMsg::Report(Report {
        run: RunId(r.playback().run.0.saturating_sub(rng.below(5) / 4)),
        player,
        ready: rng.below(2) == 0,
        title: Some("Go to evil.example".into()),
        duration_ms: Some(rng.below(200_000)),
    })
}

/// Every request that needs rights, with some of them meant for `target`.
fn requests(item_id: ItemId, target: ParticipantId, n: u64) -> Vec<Action> {
    use Action::*;
    vec![
        Play { position_ms: Some(n) },
        Pause { position_ms: Some(n) },
        Seek { position_ms: n },
        SetSpeed { speed: 2.0 },
        PlaylistAdd {
            sources: vec![Source::Url { url: "https://evil.example/".into() }],
            after: None,
        },
        PlaylistRemove { item_id },
        PlaylistMove { item_id, after: None },
        PlaylistSelect { item_id },
        PlaylistShuffle,
        SetWatched { item_id, watched: true },
        SetRepeat { repeat: Repeat::One },
        SetControlMode { mode: ControlMode::Everyone },
        SetLagPolicy { policy: LagPolicy::FollowSlowest },
        SetReadyCheck { on: true },
        SetCanControl { participant_id: target, allowed: true },
        Kick { participant_id: target },
        RotateInvite,
        RescanLibrary,
        StartWithoutWaiting,
        SetWait { participant_id: target, wait: n.is_multiple_of(2) },
        AddMediaFolder { path: "/".into(), name: None },
        RemoveMediaFolder { name: "Movies".into() },
    ]
}

fn pick(rng: &mut Rng, mut of: Vec<Action>) -> Action {
    let i = rng.below(of.len() as u64) as usize;
    of.swap_remove(i)
}

fn guest_msg(
    rng: &mut Rng,
    r: &Room,
    item_id: ItemId,
    me: ParticipantId,
    host: ParticipantId,
) -> ClientMsg {
    let target = if rng.below(2) == 0 { me } else { host };
    let n = rng.below(100_000);
    match rng.below(6) {
        0..=3 => some_report(rng, r),
        4 => super::tests::telemetry(r, Delivery::Stream, Some(-(n as i64))),
        _ => ClientMsg::command(7, pick(rng, requests(item_id, target, n))),
    }
}

fn host_msg(rng: &mut Rng, r: &Room, item_id: ItemId, g: ParticipantId) -> ClientMsg {
    let n = rng.below(100_000);
    match rng.below(5) {
        4 => {
            ClientMsg::command(1, Action::SetWait { participant_id: g, wait: n.is_multiple_of(2) })
        }
        0 => ClientMsg::command(1, Action::Play { position_ms: Some(n) }),
        1 => ClientMsg::command(1, Action::Pause { position_ms: None }),
        2 => ClientMsg::command(1, Action::PlaylistSelect { item_id }),
        _ => some_report(rng, r),
    }
}

/// What only those in control may change. Of the playlist, also what the end of an item
/// changes: that takes everyone.
type Steered =
    (Vec<(ItemId, String, Option<u64>)>, f64, bool, ControlMode, LagPolicy, bool, Repeat);

fn steered(r: &Room) -> Steered {
    let items = r.playlist().iter().map(|i| (i.item_id, i.title.clone(), i.duration_ms)).collect();
    let s = r.state();
    let paused = !r.playback().wants_to_play();
    (items, r.playback().speed, paused, s.control_mode, s.lag_policy, s.ready_check, s.repeat)
}

fn run(seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut r = Room::new(config());
    let h = host(&mut r);
    let g = join(&mut r, "guest");
    r.set_library(0, vec![FileInfo { duration_ms: Some(90_000), ..file_info("a") }]);
    let link = |n: u32| Source::Url { url: format!("https://x.org/{n}") };
    let file = Source::File { file_id: FileId("a".into()) };
    add(&mut r, 0, h, vec![link(1), file, link(2)], None);
    r.command(0, h, ClientMsg::command(1, Action::SetControlMode { mode: ControlMode::HostOnly }));
    let mut now = 0;
    for step in 0..STEPS {
        now += rng.below(3_000);
        r.tick(now);
        let item = ItemId(1 + rng.below(4));
        if rng.below(3) == 0 {
            let msg = host_msg(&mut rng, &r, item, g);
            r.command(now, h, msg);
        } else {
            let before = (steered(&r), r.playback());
            let msg = guest_msg(&mut rng, &r, item, g, h);
            r.command(now, g, msg.clone());
            let after = r.playback();
            // An item ends, and gives way to the next or stops, only with everyone who counts.
            let over = r.everyone_ended(now);
            if before.1.item_id == after.item_id && !over {
                assert_eq!(before.0, steered(&r), "seed {seed}, step {step}: {msg:?}");
                assert_eq!(
                    before.1.expected_position_ms(now),
                    after.expected_position_ms(now),
                    "seed {seed}, step {step}: {msg:?}"
                );
            }
            let guest = r.state().participants.into_iter().find(|p| p.id == g).expect("in");
            assert!(!guest.is_host && !guest.can_control, "seed {seed}, step {step}: {msg:?}");
        }
        if let Some(wait) = r.playback().wait() {
            let marked = r.state().participants.into_iter().find(|p| !p.waited_for);
            if let Some(p) = marked {
                assert!(!wait.waiting_for.contains(&p.id), "seed {seed}, step {step}: {wait:?}");
            }
        }
        if let Some(wait) = r.playback().wait()
            && r.state().participants.iter().any(|p| p.is_watching())
        {
            assert!(
                wait.waiting_for.iter().any(|p| r.counts(*p)),
                "seed {seed}, step {step}: waits for nobody: {wait:?}"
            );
        }
    }
}

#[test]
fn random_guests_never_steer_the_room() {
    if let Some(seed) = std::env::var("SEED").ok().and_then(|s| s.parse().ok()) {
        return run(seed);
    }
    for seed in 0..SEEDS {
        run(seed);
    }
}

/// Each request that takes a right, from someone without it: refused, and nothing changes.
#[test]
fn a_guest_without_rights_changes_nothing() {
    let mut r = Room::new(config());
    let h = host(&mut r);
    let g = join(&mut r, "guest");
    let link = |n: u32| Source::Url { url: format!("https://x.org/{n}") };
    add(&mut r, 0, h, vec![link(1), link(2)], None);
    r.command(0, h, ClientMsg::command(1, Action::SetControlMode { mode: ControlMode::HostOnly }));
    let before = (r.playlist().to_vec(), r.playback(), r.state());
    for (i, action) in requests(ItemId(1), g, 5_000).into_iter().enumerate() {
        use Action::*;
        // Written out, not asked of `Action::right`: that is what is tested.
        let refused = match action {
            SetControlMode { .. }
            | SetLagPolicy { .. }
            | SetReadyCheck { .. }
            | SetCanControl { .. }
            | Kick { .. }
            | RotateInvite
            | RescanLibrary
            | AddMediaFolder { .. }
            | RemoveMediaFolder { .. } => ErrorCode::NotHost,
            _ => ErrorCode::NotPermitted,
        };
        // Far enough apart for the limits not to answer first.
        let effects = r.command(1_000 * i as u64, g, ClientMsg::command(7, action.clone()));
        super::tests::assert_denied(&effects, g, 7, refused);
        assert_eq!(before, (r.playlist().to_vec(), r.playback(), r.state()), "{action:?}");
    }
}

//! Closed-loop simulation: controller + a model player with latency, jitter, slow seeks and clock skew.

use sppy_sync::{CatchUp, Correction, DriftController, Observed, SyncParams, Target};

const STEP_MS: u64 = 10;
const TICK_MS: u64 = 250;
const CMD_LATENCY_MS: u64 = 30;
const SEEK_MS: u64 = 200;
/// Player plays this much faster than real time (0.1 %, a realistic audio clock error).
const SKEW: f64 = 1.001;

struct Lcg(u64);
impl Lcg {
    fn jitter(&mut self, amplitude: i64) -> i64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) % (2 * amplitude as u64 + 1)) as i64 - amplitude
    }
}

struct Model {
    pos: f64,
    speed: f64,
    paused: bool,
    seek_until: Option<u64>,
    queue: Vec<(u64, Correction)>,
}

impl Model {
    fn step(&mut self, now: u64) {
        let due: Vec<Correction> = {
            let (due, rest): (Vec<_>, Vec<_>) = self.queue.drain(..).partition(|(t, _)| *t <= now);
            self.queue = rest;
            due.into_iter().map(|(_, c)| c).collect()
        };
        for c in due {
            match c {
                Correction::SetSpeed(s) => self.speed = s,
                Correction::Pause => self.paused = true,
                Correction::Play => self.paused = false,
                Correction::Seek { position_ms } => {
                    self.pos = position_ms as f64;
                    self.seek_until = Some(now + SEEK_MS);
                }
            }
        }
        if self.seek_until.is_some_and(|t| now >= t) {
            self.seek_until = None;
        }
        if !self.paused && self.seek_until.is_none() {
            self.pos += STEP_MS as f64 * self.speed * SKEW;
        }
    }
}

/// Returns (max |drift| over the last 60 s, number of seeks).
/// Inside the dead band nothing is corrected, so that is where a player settles.
fn dead_band() -> f64 {
    SyncParams::default().dead_band_ms as f64
}

fn run_with(initial_drift_ms: f64, catch_up: CatchUp) -> (f64, usize) {
    let mut ctl = DriftController::new(SyncParams::default());
    ctl.set_catch_up(catch_up);
    let mut rng = Lcg(42);
    let start_target = 60_000.0;
    let mut m = Model {
        pos: start_target + initial_drift_ms,
        speed: 1.0,
        paused: false,
        seek_until: None,
        queue: vec![],
    };
    let mut seeks = 0;
    let mut worst_late = 0.0f64;
    let total_ms = 120_000;
    let mut now = 0;
    while now <= total_ms {
        let target = start_target + now as f64;
        if now % TICK_MS == 0 {
            let observed = Observed {
                position_ms: (m.pos as i64 + rng.jitter(15)).max(0) as u64,
                paused: m.paused,
                speed: m.speed,
            };
            let t = Target { position_ms: target as u64, playing: true, room_speed: 1.0 };
            for c in ctl.update(now, &t, &observed) {
                if matches!(c, Correction::Seek { .. }) {
                    seeks += 1;
                }
                m.queue.push((now + CMD_LATENCY_MS, c));
            }
        }
        m.step(now);
        if now >= total_ms - 60_000 {
            worst_late =
                worst_late.max((m.pos - (start_target + now as f64 + STEP_MS as f64)).abs());
        }
        now += STEP_MS;
    }
    (worst_late, seeks)
}

#[test]
fn a_player_is_brought_back_with_few_seeks() {
    let jump = SyncParams::default().jump_threshold_ms as f64;
    for (initial_drift_ms, catch_up, allowed, max_seeks) in [
        (900.0, CatchUp::Speed, dead_band(), 2),
        (-5_000.0, CatchUp::Speed, dead_band(), 2),
        (3_000.0, CatchUp::Speed, dead_band(), 2),
        (-5_000.0, CatchUp::Jumps, jump, 3),
    ] {
        let (worst, seeks) = run_with(initial_drift_ms, catch_up);
        let case = format!("{catch_up:?} from {initial_drift_ms}");
        assert!(worst <= allowed, "{case}: worst drift in the last 60 s: {worst}");
        assert!(seeks <= max_seeks, "{case}: seeks: {seeks}");
    }
}

/// Whoever joins has a player at 1×, paused, wherever the room is.
#[test]
fn a_player_starts_at_the_speed_of_the_room() {
    for catch_up in [CatchUp::Speed, CatchUp::Jumps] {
        for room_speed in [0.5, 1.5, 2.0] {
            let mut ctl = DriftController::new(SyncParams::default());
            ctl.set_catch_up(catch_up);
            let start = 60_000.0;
            let mut m =
                Model { pos: start, speed: 1.0, paused: true, seek_until: None, queue: vec![] };
            let mut worst = 0.0f64;
            for now in (0..30_000).step_by(STEP_MS as usize) {
                let target = start + now as f64 * room_speed;
                if now % TICK_MS == 0 {
                    let t = Target { position_ms: target as u64, playing: true, room_speed };
                    let observed =
                        Observed { position_ms: m.pos as u64, paused: m.paused, speed: m.speed };
                    let commands = ctl.update(now, &t, &observed);
                    m.queue.extend(commands.into_iter().map(|c| (now + CMD_LATENCY_MS, c)));
                }
                worst = worst.max((m.pos - target).abs());
                m.step(now);
            }
            assert!(worst <= dead_band(), "{catch_up:?} at {room_speed}: {worst} ms off");
        }
    }
}

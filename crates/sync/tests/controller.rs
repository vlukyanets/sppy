use sppy_sync::{CatchUp, Correction, DriftController, Observed, SyncParams, Target};

fn target(pos: u64) -> Target {
    Target { position_ms: pos, playing: true, room_speed: 1.0 }
}

fn obs(pos: u64, speed: f64) -> Observed {
    Observed { position_ms: pos, paused: false, speed }
}

fn ctl() -> DriftController {
    DriftController::new(SyncParams::default())
}

fn speed_of(c: &[Correction]) -> Option<f64> {
    c.iter().find_map(|c| match c {
        Correction::SetSpeed(s) => Some(*s),
        _ => None,
    })
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn a_drift_is_closed_at_this_speed() {
    let slowest = SyncParams::default().min_speed_correction;
    for (case, room_speed, at, expected) in [
        ("a little ahead: in the dead band", 1.0, 10_050, None),
        ("a little behind: in the dead band", 1.0, 9_930, None),
        ("ahead", 1.0, 10_500, Some(0.95)),
        ("behind, at the highest speed", 1.0, 8_800, Some(1.08)),
        ("relative to the room's speed", 1.5, 10_500, Some(1.5 * 0.95)),
        ("just ahead, not slower than it is worth", 1.0, 10_100, Some(1.0 - slowest)),
        ("just behind, not slower than it is worth", 1.0, 9_900, Some(1.0 + slowest)),
    ] {
        let t = Target { position_ms: 10_000, playing: true, room_speed };
        let c = ctl().update(0, &t, &obs(at, room_speed));
        match (expected, speed_of(&c)) {
            (None, _) => assert!(c.is_empty(), "{case}: {c:?}"),
            (Some(e), Some(s)) => assert!(approx(s, e), "{case}: {c:?}"),
            (Some(_), None) => panic!("{case}: {c:?}"),
        }
    }
}

#[test]
fn hysteresis_exit_at_30() {
    let mut k = ctl();
    let c = k.update(0, &target(10_000), &obs(10_500, 1.0));
    assert!(approx(speed_of(&c).unwrap(), 0.95));
    let c = k.update(250, &target(10_000), &obs(10_050, 0.95));
    assert!(speed_of(&c).is_none_or(|s| !approx(s, 1.0)), "still correcting: {c:?}");
    let c = k.update(500, &target(10_000), &obs(10_020, 0.995));
    assert!(approx(speed_of(&c).unwrap(), 1.0), "{c:?}");
    assert!(k.update(750, &target(10_000), &obs(10_050, 1.0)).is_empty(), "back in dead band");
}

#[test]
fn no_duplicate_speed_commands() {
    let mut k = ctl();
    let c = k.update(0, &target(10_000), &obs(10_500, 1.0));
    assert!(speed_of(&c).is_some());
    // Player has not applied the speed yet; the same correction must not be re-sent.
    assert!(k.update(250, &target(10_000), &obs(10_500, 1.0)).is_empty());
}

#[test]
fn large_drift_seeks() {
    let mut k = ctl();
    let c = k.update(0, &target(10_000), &obs(8_000, 1.0));
    assert!(c.contains(&Correction::Seek { position_ms: 10_000 }), "{c:?}");
    assert!(k.update(500, &target(10_500), &obs(8_000, 1.0)).is_empty(), "settling");
    assert!(k.update(999, &target(10_999), &obs(8_000, 1.0)).is_empty(), "settling");
}

#[test]
fn seek_lead_adapts() {
    let mut k = ctl();
    k.update(0, &target(10_000), &obs(8_000, 1.0));
    k.update(1000, &target(11_000), &obs(10_700, 1.0));
    assert_eq!(k.seek_lead_ms(), 300);
    let c = k.update(5000, &target(20_000), &obs(17_000, 1.0));
    assert!(c.contains(&Correction::Seek { position_ms: 20_300 }), "{c:?}");
}

#[test]
fn seek_lead_capped_at_2000() {
    let mut k = ctl();
    let mut t = 0;
    for _ in 0..5 {
        k.update(t, &target(t + 10_000), &obs(t, 1.0));
        t += 1000;
        k.update(t, &target(t + 10_000), &obs(t + 9_000, 1.0));
        t += 1000;
    }
    assert_eq!(k.seek_lead_ms(), 2000);
}

/// Paused, a picture a few frames off the others shows: one seek brings it to the room's
/// moment. Only one: a paused player stands on whole frames (42 ms at 24 fps) and may
/// land a frame away, and seeking again would never end.
#[test]
fn paused_a_small_drift_is_closed_by_one_seek() {
    let band = SyncParams::default().pause_band_ms;
    assert_eq!(band, 40);
    let t = Target { position_ms: 10_000, playing: false, room_speed: 1.0 };
    let paused = |pos| Observed { position_ms: pos, paused: true, speed: 1.0 };
    let mut k = ctl();
    assert!(k.update(0, &t, &paused(10_000 + band)).is_empty());
    assert_eq!(k.update(0, &t, &paused(10_070)), vec![Correction::Seek { position_ms: 10_000 }]);
    // It landed a frame off: left there.
    assert!(k.update(2_000, &t, &paused(10_042)).is_empty());
    assert!(k.update(4_000, &t, &paused(9_958)).is_empty());
    // Far off again (frames stepped in the player): beyond the dead band, sought as before.
    assert_eq!(
        k.update(6_000, &t, &paused(10_300)),
        vec![Correction::Seek { position_ms: 10_000 }]
    );
    // A pause somewhere else gets its own seek, and so does the same moment paused again
    // after playing.
    let elsewhere = Target { position_ms: 20_000, ..t };
    assert_eq!(
        k.update(8_000, &elsewhere, &paused(20_060)),
        vec![Correction::Seek { position_ms: 20_000 }]
    );
    let playing = Target { playing: true, ..elsewhere };
    k.update(10_000, &playing, &Observed { position_ms: 20_000, paused: false, speed: 1.0 });
    k.update(12_000, &elsewhere, &paused(20_000));
    assert_eq!(
        k.update(14_000, &elsewhere, &paused(20_060)),
        vec![Correction::Seek { position_ms: 20_000 }]
    );
}

#[test]
fn play_mismatch_emits_play_and_settles() {
    let mut k = ctl();
    let c =
        k.update(0, &target(10_000), &Observed { position_ms: 10_000, paused: true, speed: 1.0 });
    assert!(c.contains(&Correction::Play), "{c:?}");
    assert!(k.update(250, &target(10_250), &obs(10_000, 1.0)).is_empty(), "settling after unpause");
}

#[test]
fn reset_settle_blocks_corrections() {
    let mut k = ctl();
    k.reset_settle(0);
    assert!(k.update(500, &target(10_000), &obs(10_500, 1.0)).is_empty());
    assert!(!k.update(1000, &target(10_000), &obs(10_500, 1.0)).is_empty());
}

#[test]
fn play_and_pause_are_corrected_while_settling() {
    for playing in [true, false] {
        let mut k = ctl();
        k.reset_settle(0); // e.g. the file just loaded
        let t = Target { position_ms: 100, playing, room_speed: 1.0 };
        let c = k.update(100, &t, &Observed { position_ms: 100, paused: playing, speed: 1.0 });
        let expected = if playing { Correction::Play } else { Correction::Pause };
        assert!(c.contains(&expected), "{c:?}");
    }
}

#[test]
fn play_from_pause_seeks_only_when_drifted() {
    let paused = Observed { position_ms: 0, paused: true, speed: 1.0 };
    let c = ctl().update(0, &target(1_200), &paused);
    assert!(c.contains(&Correction::Play), "{c:?}");
    assert!(c.contains(&Correction::Seek { position_ms: 1_200 }), "{c:?}");
    assert_eq!(ctl().update(0, &target(50), &paused), vec![Correction::Play]);
}

/// The slow seek landed 500 ms behind: seek again, compensating.
#[test]
fn large_residual_after_seek_reseeks_with_lead() {
    for told_of_the_landing in [false, true] {
        let mut k = ctl();
        k.update(0, &target(10_000), &obs(5_000, 1.0)); // seek to 10 000
        if told_of_the_landing {
            k.seek_landed(&target(10_500), 10_000);
        }
        let c = k.update(1000, &target(11_000), &obs(10_500, 1.0));
        assert_eq!(k.seek_lead_ms(), 500);
        assert!(c.contains(&Correction::Seek { position_ms: 11_500 }), "{c:?}");
    }
}

#[test]
fn small_residual_after_seek_uses_speed() {
    let mut k = ctl();
    k.update(0, &target(10_000), &obs(5_000, 1.0));
    let c = k.update(1000, &target(11_000), &obs(10_800, 1.0));
    assert!(c.iter().all(|c| !matches!(c, Correction::Seek { .. })), "{c:?}");
    assert!(speed_of(&c).is_some());
}

#[test]
fn reseeks_are_bounded() {
    let mut k = ctl();
    k.update(0, &target(10_000), &obs(5_000, 1.0));
    let mut t = 1000;
    let mut seeks = 0;
    for _ in 0..6 {
        // A player that always lands 600 ms behind whatever we ask (pathological).
        let c = k.update(t, &target(10_000 + t), &obs(10_000 + t - 600, 1.0));
        seeks += c.iter().filter(|c| matches!(c, Correction::Seek { .. })).count();
        t += 1000;
    }
    assert!(seeks <= 2, "{seeks}");
}

#[test]
fn seek_lead_shrinks_when_overshooting() {
    let mut k = ctl();
    k.update(0, &target(10_000), &obs(5_000, 1.0));
    k.update(1000, &target(11_000), &obs(10_500, 1.0)); // lead 500, reseek
    k.update(2000, &target(12_000), &obs(12_200, 1.0)); // overshot by 200
    assert_eq!(k.seek_lead_ms(), 300);
}

#[test]
fn residual_inside_dead_band_after_own_seek_is_corrected() {
    let mut k = ctl();
    k.update(0, &target(10_000), &obs(5_000, 1.0)); // seek
    // Landed 60 ms behind: inside the dead band, but we know it is our seek's error.
    let c = k.update(1_000, &target(11_000), &obs(10_940, 1.0));
    assert!(speed_of(&c).is_some_and(|s| s > 1.0), "{c:?}");
    // ...and the correction continues down to the exit threshold.
    let c = k.update(1_250, &target(11_250), &obs(11_210, 1.02));
    assert!(speed_of(&c).is_none_or(|s| s > 1.0), "still correcting: {c:?}");
}

#[test]
fn a_seek_starts_beyond_its_threshold_and_the_dead_band() {
    let p = SyncParams::default();
    // Beyond the dead band, where the speed mode would act.
    let small = p.dead_band_ms + 100;
    assert!(small < p.jump_threshold_ms);
    for (catch_up, dead_band_ms, behind, seeks) in [
        (CatchUp::Jumps, p.dead_band_ms, small, false),
        (CatchUp::Jumps, p.dead_band_ms, p.jump_threshold_ms + 200, true),
        // Past the threshold, inside the dead band.
        (CatchUp::Jumps, 2_000, 1_000, false),
        (CatchUp::Jumps, 2_000, 2_100, true),
        (CatchUp::Speed, 2_000, 1_800, false),
        (CatchUp::Speed, 2_000, 2_100, true),
    ] {
        let mut k = DriftController::new(SyncParams { dead_band_ms, ..p.clone() });
        k.set_catch_up(catch_up);
        let c = k.update(0, &target(10_000), &obs(10_000 - behind, 1.0));
        let expected = if seeks { vec![Correction::Seek { position_ms: 10_000 }] } else { vec![] };
        assert_eq!(c, expected, "{catch_up:?}, dead band {dead_band_ms}, behind {behind}");
    }
}

#[test]
fn jumps_mode_puts_back_the_room_speed() {
    // A correction of the speed mode was running when the mode changed.
    let mut c = ctl();
    let out = c.update(0, &target(10_000), &obs(9_700, 1.0));
    assert!(speed_of(&out).is_some_and(|s| s > 1.0));
    c.set_catch_up(CatchUp::Jumps);
    let out = c.update(250, &target(10_250), &obs(9_970, 1.03));
    assert_eq!(speed_of(&out), Some(1.0));
}

#[test]
fn off_mode_leaves_the_player_alone() {
    let mut c = ctl();
    c.set_catch_up(CatchUp::Off);
    let paused = Observed { position_ms: 0, paused: true, speed: 1.0 };
    assert!(c.update(0, &target(60_000), &paused).is_empty());
    assert!(c.update(5_000, &target(60_000), &obs(1_000, 1.3)).is_empty());
}

/// Left alone in the middle of a correction it plays at the room's speed, not a little faster.
#[test]
fn left_alone_the_player_gets_the_speed_of_the_room_back_once() {
    for room_speed in [1.0, 1.5] {
        let mut c = ctl();
        let t = |pos| Target { room_speed, ..target(pos) };
        let out = c.update(0, &t(10_000), &obs(9_700, room_speed));
        assert!(speed_of(&out).is_some_and(|s| s > room_speed), "{out:?}");
        assert_eq!(c.leave_alone(room_speed), Some(Correction::SetSpeed(room_speed)));
        assert_eq!(c.leave_alone(room_speed), None);
        // From then on its speed is the user's.
        assert!(c.update(500, &t(10_500), &obs(9_970, 1.3)).is_empty());
    }
}

/// The room stops for whoever is one to ten seconds behind.
fn waited_for() -> DriftController {
    let mut c = ctl();
    c.set_room_waits(Some(1_001..=10_000));
    c
}

#[test]
fn a_small_lag_is_still_closed_by_the_participant() {
    let out = waited_for().update(0, &target(10_000), &obs(9_500, 1.0));
    assert!(speed_of(&out).is_some_and(|s| s > 1.0), "{out:?}");
}

#[test]
fn being_ahead_is_corrected_as_usual() {
    let out = waited_for().update(0, &target(10_000), &obs(12_000, 1.0));
    assert!(out.iter().any(|c| matches!(c, Correction::Seek { .. })), "{out:?}");
}

#[test]
fn a_latecomer_stops_waiting_when_the_room_does_not_come() {
    let mut c = waited_for();
    // Jumping before the room stops would miss a part.
    assert!(c.update(0, &target(10_000), &obs(8_000, 1.0)).is_empty());
    assert!(c.update(2_000, &target(12_000), &obs(10_000, 1.0)).is_empty());
    let out = c.update(3_100, &target(13_100), &obs(11_100, 1.0));
    assert!(out.iter().any(|c| matches!(c, Correction::Seek { .. })), "{out:?}");
}

#[test]
fn too_far_behind_for_the_room_it_jumps_at_once() {
    let out = waited_for().update(0, &target(20_000), &obs(9_000, 1.0));
    assert!(out.iter().any(|c| matches!(c, Correction::Seek { .. })), "{out:?}");
}

/// Thresholds come from a settings field without an upper limit.
#[test]
fn huge_thresholds_do_not_overflow() {
    let p = SyncParams {
        dead_band_ms: u64::MAX,
        speed_exit_ms: u64::MAX,
        horizon_ms: u64::MAX,
        seek_threshold_ms: u64::MAX,
        settle_ms: u64::MAX,
        max_seek_lead_ms: u64::MAX,
        reseek_threshold_ms: u64::MAX,
        jump_threshold_ms: u64::MAX,
        ..SyncParams::default()
    };
    for catch_up in [CatchUp::Speed, CatchUp::Jumps] {
        let mut k = DriftController::new(p.clone());
        k.set_catch_up(catch_up);
        k.set_room_waits(Some(1 << 63..=u64::MAX));
        k.reset_settle(1000);
        k.update(2000, &target(10_000), &Observed { position_ms: 0, paused: true, speed: 1.0 });
        k.update(3000, &target(50_000), &obs(0, 1.0));
    }
    let mut k = DriftController::new(SyncParams { settle_ms: u64::MAX, ..SyncParams::default() });
    let c = k.update(0, &target(10_000), &obs(0, 1.0));
    assert!(c.contains(&Correction::Seek { position_ms: 10_000 }), "{c:?}");
    k.update(1000, &target(11_000), &obs(10_000, 1.0));
}

/// The seek's error is what the player shows when the seek lands; a stall after that is
/// ordinary drift, not a slow seek.
#[test]
fn a_stall_after_the_seek_landed_is_not_learned_as_seek_lead() {
    let mut k = ctl();
    k.update(0, &target(10_000), &obs(5_000, 1.0)); // seek to 10 000
    k.seek_landed(&target(10_150), 10_000); // landed 150 ms late
    // Then the player stalled for a second.
    let c = k.update(1000, &target(11_000), &obs(9_850, 1.0));
    assert_eq!(k.seek_lead_ms(), 150, "learned from the landing only");
    assert!(c.iter().all(|c| !matches!(c, Correction::Seek { .. })), "{c:?}");
    assert!(speed_of(&c).is_some_and(|s| s > 1.0), "the stall is closed by speed: {c:?}");
}

#[test]
fn a_landing_without_our_seek_teaches_nothing() {
    let mut k = ctl();
    k.seek_landed(&target(10_500), 10_000);
    k.update(1000, &target(11_000), &obs(11_000, 1.0));
    assert_eq!(k.seek_lead_ms(), 0);
}

/// The room plays, and so does the player, which lands its n-th seek after
/// `seek_takes(n)` ms. When it was told to seek, over `for_ms`.
fn seeks_over(for_ms: u64, seek_takes: impl Fn(usize) -> u64) -> Vec<u64> {
    let mut k = ctl();
    let mut seeks = Vec::new();
    let mut pos = 50_000;
    let mut landing = None;
    for now in (0..for_ms).step_by(50) {
        let room = target(100_000 + now);
        match landing {
            Some((at, to)) if at <= now => {
                pos = to;
                landing = None;
                k.seek_landed(&room, pos);
            }
            Some(_) => {}
            None => pos += 50,
        }
        if now % 250 != 0 || landing.is_some() {
            continue;
        }
        for c in k.update(now, &room, &obs(pos, 1.0)) {
            if let Correction::Seek { position_ms } = c {
                seeks.push(now);
                landing = Some((now + seek_takes(seeks.len()), position_ms));
            }
        }
    }
    seeks
}

#[test]
fn quick_seeks_after_slow_ones_do_not_go_on_forever() {
    // Nothing is cached at first; the lead learned then is far too long later.
    let seeks = seeks_over(40_000, |n| match n {
        1 => 1_400,
        2 => 1_950,
        _ => 100,
    });
    assert!(seeks.last().is_some_and(|at| *at < 10_000), "sought at {seeks:?}");
}

#[test]
fn seeks_slower_than_the_seek_threshold_teach_the_lead_too() {
    let seeks = seeks_over(40_000, |_| 1_900);
    assert!(seeks.last().is_some_and(|at| *at < 10_000), "sought at {seeks:?}");
}

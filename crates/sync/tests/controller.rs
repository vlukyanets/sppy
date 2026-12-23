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
fn defaults_match_spec() {
    let p = SyncParams::default();
    assert_eq!(
        (
            p.dead_band_ms,
            p.speed_exit_ms,
            p.horizon_ms,
            p.seek_threshold_ms,
            p.settle_ms,
            p.max_seek_lead_ms
        ),
        (100, 30, 10_000, 1500, 1000, 2000)
    );
    assert!(approx(p.max_speed_correction, 0.08));
}

#[test]
fn in_dead_band_nothing() {
    assert!(ctl().update(0, &target(10_000), &obs(10_050, 1.0)).is_empty());
    assert!(ctl().update(0, &target(10_000), &obs(9_930, 1.0)).is_empty());
}

#[test]
fn ahead_slows_down() {
    let c = ctl().update(0, &target(10_000), &obs(10_500, 1.0));
    assert!(approx(speed_of(&c).unwrap(), 0.95), "{c:?}");
}

#[test]
fn behind_speeds_up_capped() {
    let c = ctl().update(0, &target(10_000), &obs(8_800, 1.0));
    assert!(approx(speed_of(&c).unwrap(), 1.08), "{c:?}");
}

#[test]
fn speed_relative_to_room_speed() {
    let t = Target { position_ms: 10_000, playing: true, room_speed: 1.5 };
    let c = ctl().update(0, &t, &obs(10_500, 1.5));
    assert!(approx(speed_of(&c).unwrap(), 1.5 * 0.95), "{c:?}");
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

#[test]
fn paused_room_seeks_on_drift() {
    let t = Target { position_ms: 10_000, playing: false, room_speed: 1.0 };
    let paused = |pos| Observed { position_ms: pos, paused: true, speed: 1.0 };
    assert_eq!(
        ctl().update(0, &t, &paused(10_200)),
        vec![Correction::Seek { position_ms: 10_000 }]
    );
    assert!(ctl().update(0, &t, &paused(10_030)).is_empty());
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
fn pause_mismatch_emits_pause() {
    let t = Target { position_ms: 10_000, playing: false, room_speed: 1.0 };
    let c = ctl().update(0, &t, &obs(10_000, 1.0));
    assert!(c.contains(&Correction::Pause), "{c:?}");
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
fn play_mismatch_ignores_settle() {
    let mut k = ctl();
    k.reset_settle(0); // e.g. the file just loaded
    let c = k.update(100, &target(100), &Observed { position_ms: 0, paused: true, speed: 1.0 });
    assert!(c.contains(&Correction::Play), "{c:?}");
}

#[test]
fn pause_mismatch_ignores_settle() {
    let mut k = ctl();
    k.reset_settle(0);
    let t = Target { position_ms: 5_000, playing: false, room_speed: 1.0 };
    let c = k.update(100, &t, &obs(5_000, 1.0));
    assert!(c.contains(&Correction::Pause), "{c:?}");
}

#[test]
fn play_from_pause_seeks_when_drifted() {
    let mut k = ctl();
    let c = k.update(0, &target(1_200), &Observed { position_ms: 0, paused: true, speed: 1.0 });
    assert!(c.contains(&Correction::Play), "{c:?}");
    assert!(c.contains(&Correction::Seek { position_ms: 1_200 }), "{c:?}");
}

#[test]
fn play_from_pause_no_seek_when_close() {
    let mut k = ctl();
    let c = k.update(0, &target(50), &Observed { position_ms: 0, paused: true, speed: 1.0 });
    assert_eq!(c, vec![Correction::Play]);
}

#[test]
fn large_residual_after_seek_reseeks_with_lead() {
    let mut k = ctl();
    k.update(0, &target(10_000), &obs(5_000, 1.0)); // seek to 10 000
    // The slow seek landed 500 ms behind: seek again, compensating.
    let c = k.update(1000, &target(11_000), &obs(10_500, 1.0));
    assert_eq!(k.seek_lead_ms(), 500);
    assert!(c.contains(&Correction::Seek { position_ms: 11_500 }), "{c:?}");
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
fn correction_has_a_minimum_rate() {
    let p = SyncParams::default();
    let c = ctl().update(0, &target(10_000), &obs(10_100, 1.0));
    let s = speed_of(&c).unwrap();
    assert!(s <= 1.0 - p.min_speed_correction + 1e-9, "{s}");
    let c = ctl().update(0, &target(10_000), &obs(9_900, 1.0));
    assert!(speed_of(&c).unwrap() >= 1.0 + p.min_speed_correction - 1e-9);
}

fn jumping() -> DriftController {
    let mut c = ctl();
    c.set_catch_up(CatchUp::Jumps);
    c
}

#[test]
fn jumps_mode_leaves_drift_below_the_jump_threshold_alone() {
    let p = SyncParams::default();
    // Beyond the dead band, where the speed mode would act.
    let drift = p.dead_band_ms + 100;
    assert!(drift < p.jump_threshold_ms);
    assert!(jumping().update(0, &target(10_000), &obs(10_000 - drift, 1.0)).is_empty());
}

#[test]
fn jumps_mode_seeks_instead_of_changing_speed() {
    let p = SyncParams::default();
    let behind = 10_000 - p.jump_threshold_ms - 200;
    let out = jumping().update(0, &target(10_000), &obs(behind, 1.0));
    assert_eq!(out, vec![Correction::Seek { position_ms: 10_000 }]);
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

/// The room goes back to whoever is more than a second behind.
fn waited_for() -> DriftController {
    let mut c = ctl();
    c.set_room_comes_back(Some(1_000));
    c
}

#[test]
fn a_latecomer_waits_for_the_room_to_come_back() {
    // Catching up as well would overshoot once the room has come back.
    assert!(waited_for().update(0, &target(10_000), &obs(8_000, 1.0)).is_empty());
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
    assert!(c.update(0, &target(10_000), &obs(8_000, 1.0)).is_empty());
    assert!(c.update(2_000, &target(12_000), &obs(10_000, 1.0)).is_empty());
    let out = c.update(3_100, &target(13_100), &obs(11_100, 1.0));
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
        k.set_room_comes_back(Some(1 << 63));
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
fn a_slow_landing_still_reseeks_with_lead() {
    let mut k = ctl();
    k.update(0, &target(10_000), &obs(5_000, 1.0));
    k.seek_landed(&target(10_500), 10_000); // landed 500 ms late
    let c = k.update(1000, &target(11_000), &obs(10_500, 1.0));
    assert_eq!(k.seek_lead_ms(), 500);
    assert!(c.contains(&Correction::Seek { position_ms: 11_500 }), "{c:?}");
}

#[test]
fn a_landing_without_our_seek_teaches_nothing() {
    let mut k = ctl();
    k.seek_landed(&target(10_500), 10_000);
    k.update(1000, &target(11_000), &obs(11_000, 1.0));
    assert_eq!(k.seek_lead_ms(), 0);
}

fn with_dead_band(ms: u64) -> DriftController {
    DriftController::new(SyncParams { dead_band_ms: ms, ..SyncParams::default() })
}

#[test]
fn a_dead_band_beyond_the_seek_threshold_still_leaves_what_is_inside_it_alone() {
    // 1.8 s behind: past the seek threshold (1.5 s), inside the dead band.
    assert!(with_dead_band(2000).update(0, &target(10_000), &obs(8_200, 1.0)).is_empty());
    let c = with_dead_band(2000).update(0, &target(10_000), &obs(7_900, 1.0));
    assert!(c.contains(&Correction::Seek { position_ms: 10_000 }), "{c:?}");
}

#[test]
fn jumps_mode_leaves_what_is_inside_a_dead_band_beyond_the_jump_threshold_alone() {
    let mut c = with_dead_band(2000);
    c.set_catch_up(CatchUp::Jumps);
    assert!(c.update(0, &target(10_000), &obs(9_000, 1.0)).is_empty());
    let mut c = with_dead_band(2000);
    c.set_catch_up(CatchUp::Jumps);
    assert_eq!(
        c.update(0, &target(10_000), &obs(7_900, 1.0)),
        vec![Correction::Seek { position_ms: 10_000 }]
    );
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

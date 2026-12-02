mod common;
mod support;

use std::time::Duration;

use common::*;
use sppy_client_core::api::{UiCommand, UiEvent};
use sppy_player::fake::{FakeCmd, FakeConfig};
use support::*;

fn slow() -> FakeConfig {
    FakeConfig { cmd_latency_ms: 60, seek_delay_ms: 400, ..FakeConfig::default() }
}

#[tokio::test]
async fn two_clients_stay_within_the_dead_band() {
    let band = sppy_sync::SyncParams::default().dead_band_ms as i64;
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", slow()).await;
    add_and_play(&a, &["u1"]).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let mut worst_pair = 0i64;
    let mut worst_a = 0i64;
    let mut worst_b = 0i64;
    let (mut drifts_a, mut drifts_b) = (Vec::new(), Vec::new());
    for _ in 0..(20_000 / 250) {
        let (pa, pb) = (a.remote().position_ms() as i64, b.remote().position_ms() as i64);
        worst_pair = worst_pair.max((pa - pb).abs());
        let (da, db) = (a.drift(), b.drift());
        drifts_a.push(da);
        drifts_b.push(db);
        worst_a = worst_a.max(da.abs());
        worst_b = worst_b.max(db.abs());
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let report = format!(
        "pairwise {worst_pair}, a {worst_a}, b {worst_b}; drifts a={drifts_a:?} b={drifts_b:?}"
    );
    assert!(worst_pair <= 2 * band, "{report}");
    assert!(worst_a <= band, "{report}");
    assert!(worst_b <= band, "{report}");
    server.shutdown().await;
}

#[tokio::test]
async fn concurrent_seeks_converge_without_request_storm() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", slow()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    let mut notices = a.handle.subscribe_events();
    a.remote().user_seek(100_000);
    tokio::time::sleep(Duration::from_millis(10)).await;
    b.remote().user_seek(200_000);
    tokio::time::sleep(Duration::from_secs(4)).await;
    eventually("both in sync after seeks", SYNC_SECS, || a.synced() && b.synced()).await;
    let pos = a.remote().position_ms();
    assert!((100_000..215_000).contains(&pos), "landed on one of the seeks: {pos}");
    let mut seeks = 0;
    while let Ok(ev) = notices.try_recv() {
        if matches!(&ev, UiEvent::Notice(t) if t.contains("jumped to")) {
            seeks += 1;
        }
    }
    assert!(seeks <= 2, "seek requests: {seeks}");
    server.shutdown().await;
}

#[tokio::test]
async fn short_stall_does_not_hold_room() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    b.remote().set_buffering(true);
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!a.remote().paused(), "a must keep playing during b's short stall");
    }
    b.remote().set_buffering(false);
    eventually("b caught up", SYNC_SECS, || b.synced()).await;
    assert!(!a.remote().paused());
    server.shutdown().await;
}

#[tokio::test]
async fn long_stall_holds_and_resumes_with_reserve() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config();
    cfg.stall_hold_secs = 2;
    let server = start_server(dir.path(), cfg).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    b.remote().set_cache_ahead(0, false);
    b.remote().set_buffering(true);
    eventually("room held, a paused", 5, || a.remote().paused()).await;
    b.remote().set_cache_ahead(3_000, false);
    b.remote().set_buffering(false);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(a.remote().paused(), "3 s of reserve is not enough to resume");
    b.remote().set_cache_ahead(10_000, false);
    eventually("room resumed", 3, || !a.remote().paused()).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    let _ = UiCommand::Play;
    server.shutdown().await;
}

#[tokio::test]
async fn slow_seeking_player_does_not_move_the_room() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b =
        guest(&server, "bob", FakeConfig { seek_delay_ms: 1_300, ..FakeConfig::default() }).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    let mut notices = a.handle.subscribe_events();
    a.send(UiCommand::Seek(200_000));
    eventually("b followed", SYNC_SECS, || b.synced() && b.remote().position_ms() > 199_000).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut seeks = Vec::new();
    while let Ok(ev) = notices.try_recv() {
        if let UiEvent::Notice(t) = ev
            && t.contains("jumped to")
        {
            seeks.push(t);
        }
    }
    assert_eq!(seeks.len(), 1, "only the host's seek: {seeks:?}");
    server.shutdown().await;
}

#[tokio::test]
async fn with_the_ready_check_the_start_waits_for_everyone_to_press_ready() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    a.send(UiCommand::SetReadyCheck(true));
    eventually("the check is on for b", 5, || snap(&b.handle).room.is_some_and(|r| r.ready_check))
        .await;
    a.send(UiCommand::PlaylistAdd(vec![url("u1")]));
    a.send(UiCommand::Play);
    eventually("both loaded", 5, || {
        snap(&a.handle).room.is_some_and(|r| {
            r.participants.iter().all(|p| matches!(p.status, sppy_proto::MediaStatus::Ready { .. }))
        })
    })
    .await;
    a.send(UiCommand::SetReady(true));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!is_playing(&a), "b has not pressed Ready");
    b.send(UiCommand::SetReady(true));
    eventually("the room started", 5, || is_playing(&a) && is_playing(&b)).await;
    server.shutdown().await;
}

/// Someone who took their Ready back while watching keeps the room from resuming, even
/// when the other one resumes in the player window; both players say whom it waits for.
#[tokio::test]
async fn a_resume_waits_for_whoever_took_ready_back() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    a.send(UiCommand::SetReadyCheck(true));
    eventually("the check is on for b", 5, || snap(&b.handle).room.is_some_and(|r| r.ready_check))
        .await;
    a.send(UiCommand::PlaylistAdd(vec![url("u1")]));
    a.send(UiCommand::Play);
    a.send(UiCommand::SetReady(true));
    b.send(UiCommand::SetReady(true));
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;

    b.send(UiCommand::SetReady(false));
    a.remote().user_pause(true);
    eventually("room paused", 3, || !is_playing(&b) && b.remote().paused()).await;
    a.remote().user_pause(false);
    let waits = |p: &Peer| {
        p.remote().commands().iter().any(
            |c| matches!(c, FakeCmd::Osd(t) if t.contains("Waiting for") && t.contains("not ready")),
        )
    };
    eventually("both players say whom the room waits for", 3, || waits(&a) && waits(&b)).await;
    eventually("a's player stands still again", 3, || a.remote().paused()).await;
    assert!(!is_playing(&a));
    b.send(UiCommand::SetReady(true));
    eventually("the room goes on", 5, || is_playing(&a) && !a.remote().paused()).await;
    server.shutdown().await;
}

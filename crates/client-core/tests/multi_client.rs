mod common;
mod support;

use std::time::Duration;

use common::*;
use sppy_client_core::api::{ConnState, UiCommand, UiEvent, spawn_client};
use sppy_player::fake::{FakeConfig, FakeLauncher};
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

/// A seek key held down in the player moves it many times a second: the room gets a few of
/// those seeks, not each one, and still ends where the player did.
#[tokio::test]
async fn a_held_seek_key_sends_a_few_seeks_and_lands_where_the_player_did() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    // A player that lands each seek before the next key repeat (VLC, mpv on a local file).
    let quick = FakeConfig { seek_delay_ms: 5, ..FakeConfig::default() };
    let a = host(&server, quick).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    let mut events = b.handle.subscribe_events();
    for i in 1..=40 {
        a.remote().user_seek(100_000 + i * 5_000);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    eventually("b followed to the end", SYNC_SECS, || {
        b.synced() && b.remote().position_ms() > 299_000
    })
    .await;
    assert!(a.remote().position_ms() > 299_000, "a was not pulled back");
    let (mut seeks, mut errors) = (0, Vec::new());
    while let Ok(ev) = events.try_recv() {
        match ev {
            UiEvent::Notice(t) if t.contains("jumped to") => seeks += 1,
            UiEvent::Error(e) => errors.push(e),
            _ => {}
        }
    }
    assert!(seeks <= 8, "seeks the room made: {seeks}");
    assert!(errors.is_empty(), "{errors:?}");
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

/// Someone whose player cannot start (not installed) is not waited for at every start:
/// the room learns there is no player, as when it was closed.
#[tokio::test]
async fn a_participant_without_a_player_does_not_hold_up_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let launcher = FakeLauncher::new(FakeConfig::default());
    launcher.set_not_installed(true);
    let b = spawn_client(config("bob"), launcher);
    let address =
        format!("sppys://{}/{}#{}", server.local_addr, server.invite_token(), server.cert_pin);
    b.commands.send(UiCommand::Connect { address, nickname: "bob".into() }).unwrap();
    eventually("bob is in", 5, || snap(&b).connection == ConnState::Connected).await;
    a.send(UiCommand::PlaylistAdd(vec![url("u1")]));
    a.send(UiCommand::Play);
    eventually("the room started without bob", 5, || is_playing(&a)).await;
    eventually("everyone sees bob has no player", 5, || {
        snap(&a.handle).room.is_some_and(|r| {
            r.participants
                .iter()
                .any(|p| p.nickname == "bob" && p.status == sppy_proto::MediaStatus::PlayerClosed)
        })
    })
    .await;
    server.shutdown().await;
}

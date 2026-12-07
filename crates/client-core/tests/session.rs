mod common;
mod support;

use std::time::Duration;

use common::*;
use sppy_client_core::api::UiCommand;
use sppy_player::fake::{FakeCmd, FakeConfig};
use sppy_player::{MediaSource, PlayerEvent};
use sppy_proto::*;
use support::*;

#[tokio::test]
async fn single_client_follows_server() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let h = host(&server, FakeConfig::default()).await;
    add_and_play(&h, &["u1"]).await;
    eventually("fake playing", 3, || h.launcher.remote().is_some_and(|r| !r.paused())).await;
    assert!(
        h.remote()
            .commands()
            .contains(&FakeCmd::Load(MediaSource::Link("https://example.invalid/u1".into())))
    );
    eventually("in sync", SYNC_SECS, || h.synced()).await;
    server.shutdown().await;
}

#[tokio::test]
async fn ui_seek_moves_player() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let h = host(&server, FakeConfig::default()).await;
    add_and_play(&h, &["u1"]).await;
    h.send(UiCommand::Seek(120_000));
    eventually("player near 120 s", 5, || (120_000..125_000).contains(&h.remote().position_ms()))
        .await;
    eventually("in sync", SYNC_SECS, || h.synced()).await;
    server.shutdown().await;
}

#[tokio::test]
async fn a_player_that_cannot_report_its_cache_is_ready_once_open() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    // VLC cannot tell how much it has buffered ahead.
    let h = host(&server, FakeConfig { cache_ahead: false, ..FakeConfig::default() }).await;
    add_and_play(&h, &["u1"]).await;
    eventually("fake playing", 5, || h.launcher.remote().is_some_and(|r| !r.paused())).await;
    eventually("in sync", SYNC_SECS, || h.synced()).await;
    server.shutdown().await;
}

#[tokio::test]
async fn user_pause_in_player_propagates() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    a.remote().user_pause(true);
    eventually("b paused", 2, || b.remote().paused()).await;
    let (pa, pb) = (a.remote().position_ms() as i64, b.remote().position_ms() as i64);
    // Both end up on the moment A stopped at: the room takes A's own position, and B,
    // which may stop up to the dead band away, jumps there once (within a frame, which
    // is exact for the fake player). B lands after its settle time (up to a second) and
    // a seek: on a slow machine that takes more than 2 s.
    let band = sppy_sync::SyncParams::default().pause_band_ms as i64;
    eventually("both within the pause band of the room's pause", 5, || {
        let (ra, rb) = (a.remote(), b.remote());
        let room = snap(&b.handle).playback.filter(|p| p.paused).map(|p| p.position_ms as i64);
        trace(format!(
            "a pos={} paused={} | b pos={} paused={} | room {room:?}",
            ra.position_ms(),
            ra.paused(),
            rb.position_ms(),
            rb.paused()
        ));
        room.is_some_and(|room| {
            [ra.position_ms(), rb.position_ms()].iter().all(|&p| (p as i64 - room).abs() <= band)
        })
    })
    .await;
    assert!((pa - pb).abs() < 1000, "{pa} vs {pb}");
    assert!(!is_playing(&a));
    server.shutdown().await;
}

/// Real players report no position while paused: resuming in the player must continue
/// from where it paused, not from where it would be had it played all along.
#[tokio::test]
async fn user_resume_in_player_continues_from_the_pause() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    a.remote().user_pause(true);
    eventually("room paused", 2, || !is_playing(&a) && b.remote().paused()).await;
    let paused_at = a.remote().position_ms();
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    a.remote().user_pause(false);
    eventually("room playing", 2, || is_playing(&b) && !b.remote().paused()).await;
    let room = snap(&b.handle).playback.unwrap().position_ms;
    assert!(room < paused_at + 500, "paused at {paused_at} ms, the room went on from {room} ms");
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    assert!(a.remote().position_ms() < paused_at + 1500, "a jumped ahead");
    server.shutdown().await;
}

#[tokio::test]
async fn user_seek_in_player_propagates() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    b.remote().user_seek(300_000);
    eventually("a jumped", 3, || a.remote().position_ms() > 299_000).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    server.shutdown().await;
}

#[tokio::test]
async fn denied_user_pause_reverted() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    a.send(UiCommand::SetControlMode(ControlMode::HostOnly));
    add_and_play(&a, &["u1"]).await;
    eventually("b in sync", SYNC_SECS, || b.synced()).await;
    b.remote().user_pause(true);
    eventually("b resumed", 3, || !b.remote().paused()).await;
    assert!(
        b.remote().commands().contains(&FakeCmd::Osd("No permission to control playback".into()))
    );
    assert!(is_playing(&a));
    eventually("b in sync again", SYNC_SECS, || b.synced()).await;
    server.shutdown().await;
}

#[tokio::test]
async fn item_end_advances_both() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let fake = FakeConfig { duration_ms: 2_000, ..FakeConfig::default() };
    let a = host(&server, fake.clone()).await;
    let b = guest(&server, "bob", fake).await;
    add_and_play(&a, &["u1", "u2"]).await;
    let loaded_u2 = |p: &Peer| {
        p.remote()
            .commands()
            .contains(&FakeCmd::Load(MediaSource::Link("https://example.invalid/u2".into())))
    };
    eventually("both on item 2", 8, || loaded_u2(&a) && loaded_u2(&b)).await;
    // Item 2 is short and may already have ended: check that it started (hold released).
    eventually("room started item 2", 5, || {
        snap(&a.handle).playback.is_some_and(|p| p.item_id == Some(ItemId(2)) && p.hold.is_none())
    })
    .await;
    server.shutdown().await;
}

#[tokio::test]
async fn player_crash_restarts_once() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    a.remote().exit(Some(1));
    eventually("relaunched", 3, || a.launcher.launches() == 2).await;
    eventually("reloaded", 3, || {
        a.remote()
            .commands()
            .contains(&FakeCmd::Load(MediaSource::Link("https://example.invalid/u1".into())))
    })
    .await;
    eventually("in sync", SYNC_SECS, || a.synced()).await;
    assert!(snap(&a.handle).player_open);
    server.shutdown().await;
}

fn my_status(p: &Peer) -> Option<MediaStatus> {
    let s = snap(&p.handle);
    let me = s.me?;
    s.room?.participants.into_iter().find(|x| x.id == me).map(|x| x.status)
}

#[tokio::test]
async fn second_crash_marks_closed() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    a.remote().exit(None);
    eventually("relaunched", 3, || a.launcher.launches() == 2).await;
    a.remote().exit(None);
    eventually("closed", 3, || !snap(&a.handle).player_open).await;
    eventually("server knows", 3, || my_status(&a) == Some(MediaStatus::PlayerClosed)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(a.launcher.launches(), 2);
    server.shutdown().await;
}

#[tokio::test]
async fn clean_exit_marks_closed_and_open_player_relaunches() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    b.remote().exit(Some(0));
    eventually("b closed", 3, || my_status(&b) == Some(MediaStatus::PlayerClosed)).await;
    assert_eq!(b.launcher.launches(), 1);
    assert!(is_playing(&a), "room goes on without b");
    b.send(UiCommand::OpenPlayer);
    eventually("b relaunched", 3, || b.launcher.launches() == 2).await;
    eventually("b in sync", SYNC_SECS, || b.synced()).await;
    server.shutdown().await;
}

#[tokio::test]
async fn load_failure_reported_room_continues() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    b.remote().fail_load("yt-dlp failed");
    eventually("failed status", 3, || matches!(my_status(&b), Some(MediaStatus::Failed { .. })))
        .await;
    assert!(is_playing(&a));
    eventually("a in sync", SYNC_SECS, || a.synced()).await;
    server.shutdown().await;
}

/// The URL in the player's error carries this participant's session token: neither the
/// window nor the room may see it.
#[tokio::test]
async fn a_load_failure_keeps_the_session_token_out_of_sight() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    let mut events = b.handle.subscribe_events();
    add_and_play(&a, &["u1"]).await;
    b.remote().fail_load("yt-dlp: [generic] 0123456789abcdef?t=SECRET-TOKEN: HTTP Error 404");
    let failed = |p: &Peer| {
        let s = snap(&p.handle);
        s.room?.participants.into_iter().find_map(|x| match x.status {
            MediaStatus::Failed { message } if x.nickname == "bob" => Some(message),
            _ => None,
        })
    };
    eventually("the room sees bob failed", 3, || failed(&a).is_some()).await;
    let seen = failed(&a).unwrap();
    assert!(!seen.contains("SECRET-TOKEN") && seen.contains("?t=…"), "{seen}");
    let mut shown = Vec::new();
    while let Ok(ev) = events.try_recv() {
        if let sppy_client_core::api::UiEvent::Error(t) = ev {
            shown.push(t);
        }
    }
    assert!(shown.iter().any(|t| t.contains("could not open")), "{shown:?}");
    assert!(shown.iter().all(|t| !t.contains("SECRET-TOKEN")), "{shown:?}");
    server.shutdown().await;
}

#[tokio::test]
async fn load_failure_everywhere_skips_item() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    add_and_play(&a, &["u1", "u2"]).await;
    a.remote().fail_load("yt-dlp failed");
    eventually("moved to item 2", 3, || {
        snap(&a.handle).playback.is_some_and(|p| p.item_id == Some(ItemId(2)))
    })
    .await;
    let _ = PlayerEvent::Eof;
    server.shutdown().await;
}

#[tokio::test]
async fn reselecting_the_current_item_does_not_wait_forever() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    // Double-click on the item that is already playing: the server restarts it and resets
    // everyone to Loading; the players already have the file loaded.
    let seq = snap(&a.handle).playback.unwrap().seq;
    tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    b.send(UiCommand::PlaylistSelect(ItemId(1)));
    eventually("restarted from the beginning", 3, || {
        snap(&a.handle).playback.is_some_and(|p| p.seq > seq && p.position_ms < 2_000)
    })
    .await;
    eventually("hold released again", 5, || {
        snap(&a.handle).playback.is_some_and(|p| p.hold.is_none())
    })
    .await;
    eventually("both playing in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    server.shutdown().await;
}

#[tokio::test]
async fn pressing_play_while_the_room_waits_explains_why() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config();
    cfg.stall_hold_secs = 1;
    let server = start_server(dir.path(), cfg).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    b.remote().set_cache_ahead(0, false);
    b.remote().set_buffering(true);
    eventually("room waits for bob, a paused", 5, || a.remote().paused()).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let waiting = |p: &Peer| {
        p.remote()
            .commands()
            .iter()
            .filter(|c| matches!(c, FakeCmd::Osd(t) if t.starts_with("Waiting for")))
            .count()
    };
    let before = waiting(&a);
    a.remote().user_pause(false);
    eventually("explained in the player", 3, || waiting(&a) > before).await;
    eventually("a paused again", 3, || a.remote().paused()).await;
    server.shutdown().await;
}

#[tokio::test]
async fn drift_of_each_participant_is_visible_to_everyone() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    let bob = snap(&b.handle).me.unwrap();
    eventually("a sees bob's drift", 5, || {
        snap(&a.handle).progress.get(&bob).and_then(|e| e.drift_ms).is_some_and(|d| d.abs() < 200)
    })
    .await;
    server.shutdown().await;
}

#[tokio::test]
async fn own_actions_are_not_repeated_on_the_osd() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    a.remote().user_pause(true);
    let osd = |p: &Peer, text: &str| {
        p.remote().commands().iter().any(|c| matches!(c, FakeCmd::Osd(t) if t == text))
    };
    eventually("bob is told", 3, || osd(&b, "host paused")).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!osd(&a, "host paused"), "the host saw their own pause");
    assert!(!osd(&b, "host joined") && !osd(&b, "bob joined"), "joins stay out of the OSD");
    server.shutdown().await;
}

#[tokio::test]
async fn restart_player_relaunches_and_resyncs() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("in sync", SYNC_SECS, || a.synced()).await;
    a.send(UiCommand::RestartPlayer);
    eventually("relaunched", 3, || a.launcher.launches() == 2).await;
    eventually("in sync again", SYNC_SECS, || a.synced()).await;
    assert!(snap(&a.handle).player_open);
    server.shutdown().await;
}

#[tokio::test]
async fn missing_player_is_reported_clearly() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let launcher = sppy_player::fake::FakeLauncher::new(FakeConfig::default());
    launcher.set_not_installed(true);
    let handle = sppy_client_core::api::spawn_client(
        sppy_client_core::config::ClientConfig { nickname: "host".into(), ..Default::default() },
        launcher,
    );
    let mut events = handle.subscribe_events();
    handle
        .commands
        .send(UiCommand::BecomeHostConnect {
            listen: server.local_addr,
            host_token: server.host_token.clone(),
            nickname: "host".into(),
            pin: server.cert_pin.clone(),
        })
        .unwrap();
    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(e @ sppy_client_core::api::UiEvent::PlayerUnavailable(_)) =
                events.recv().await
            {
                return e;
            }
        }
    })
    .await
    .expect("PlayerUnavailable event");
    let sppy_client_core::api::UiEvent::PlayerUnavailable(text) = ev else { unreachable!() };
    assert!(text.contains("not found"), "{text}");
    server.shutdown().await;
}

/// Adding twice in a row, before the room answered the first time, keeps the order.
#[tokio::test]
async fn quick_adds_keep_their_order() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let h = host(&server, FakeConfig::default()).await;
    for batch in [vec!["a1", "a2"], vec!["b1"], vec!["c1", "c2"]] {
        h.send(UiCommand::PlaylistAdd(batch.into_iter().map(url).collect()));
    }
    let titles = || -> Vec<String> {
        let url_of = |i: Item| match i.source {
            Source::Url { url } => url,
            Source::File { file_id } => file_id.0,
        };
        snap(&h.handle).playlist.into_iter().map(url_of).collect()
    };
    eventually("all added", 5, || titles().len() == 5).await;
    let expected: Vec<String> = ["a1", "a2", "b1", "c1", "c2"]
        .iter()
        .map(|u| format!("https://example.invalid/{u}"))
        .collect();
    assert_eq!(titles(), expected);
    // Then, with the playlist known, still at the end.
    h.send(UiCommand::PlaylistAdd(vec![url("d1")]));
    eventually("appended", 5, || titles().last().is_some_and(|t| t.ends_with("/d1"))).await;
    server.shutdown().await;
}

/// The app may start without a nickname (first run) or the user may change it before
/// hosting: the host joins its own room with the nickname typed, not the one it started with.
#[tokio::test]
async fn the_host_joins_with_the_nickname_typed() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let launcher = sppy_player::fake::FakeLauncher::new(FakeConfig::default());
    let handle = sppy_client_core::api::spawn_client(
        sppy_client_core::config::ClientConfig::default(),
        launcher.clone(),
    );
    handle
        .commands
        .send(UiCommand::BecomeHostConnect {
            listen: server.local_addr,
            host_token: server.host_token.clone(),
            nickname: "Jack".into(),
            pin: server.cert_pin.clone(),
        })
        .unwrap();
    let names =
        || snap(&handle).room.map(|r| r.participants.iter().map(|p| p.nickname.clone()).collect());
    eventually("host in the room", 5, || names() == Some(vec!["Jack".to_string()])).await;
    server.shutdown().await;
}

/// A jump can be taken back: everyone returns to where the room was, and taking it back
/// is not itself offered for undoing.
#[tokio::test]
async fn a_jump_can_be_undone_by_anyone_in_control() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    let before = a.handle.expected_position_ms().unwrap();
    b.remote().user_seek(300_000);
    eventually("a offered the undo", 3, || snap(&a.handle).undo_seek.is_some()).await;
    let undo = snap(&a.handle).undo_seek.unwrap();
    assert!(
        undo.back_to_ms.abs_diff(before) < 1_500,
        "back to {} ms, was at {before} ms",
        undo.back_to_ms
    );
    assert_eq!((undo.to_ms, undo.by.as_str()), (300_000, "bob"));

    a.send(UiCommand::UndoSeek);
    eventually("b back", 5, || b.remote().position_ms() < 60_000).await;
    eventually("both in sync", SYNC_SECS, || a.synced() && b.synced()).await;
    assert!(snap(&a.handle).undo_seek.is_none(), "the undo is not offered back");
    eventually("bob may take the undo back", 3, || {
        snap(&b.handle).undo_seek.is_some_and(|u| u.by == "host")
    })
    .await;

    // Another item: nothing to undo there.
    a.send(UiCommand::PlaylistAdd(vec![url("u2")]));
    let second = || snap(&a.handle).playlist.get(1).map(|i| i.item_id);
    eventually("second item", 3, || second().is_some()).await;
    let second = second().unwrap();
    a.send(UiCommand::PlaylistSelect(second));
    eventually("b on the second item", 3, || {
        snap(&b.handle).playback.unwrap().item_id == Some(second)
    })
    .await;
    eventually("no undo on another item", 3, || snap(&b.handle).undo_seek.is_none()).await;
    // Nobody jumped on the new item: a seek still under way when it loaded is no jump.
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert_eq!(snap(&b.handle).undo_seek, None);
    server.shutdown().await;
}

//! A personal offset shifts my player against the room, and nothing else.

mod common;
mod support;

use common::*;
use sppy_client_core::api::UiCommand;
use sppy_player::fake::FakeConfig;
use support::*;

fn with_offset(nick: &str, offset_ms: i64) -> sppy_client_core::config::ClientConfig {
    let mut c = config(nick);
    c.player.offset_ms = offset_ms;
    c
}

/// My player's distance from the room position, less `offset_ms`.
fn off_by(p: &Peer, offset_ms: i64) -> Option<i64> {
    let r = p.launcher.remote()?;
    let room = p.handle.expected_position_ms()? as i64;
    Some(r.position_ms() as i64 - room - offset_ms)
}

fn in_sync_with_offset(p: &Peer, offset_ms: i64) -> bool {
    let band = sppy_sync::SyncParams::default().dead_band_ms as i64;
    p.launcher.remote().is_some_and(|r| !r.paused())
        && off_by(p, offset_ms).is_some_and(|d| d.abs() <= band)
}

#[tokio::test]
async fn my_player_runs_ahead_by_the_offset_and_the_room_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host_with(&server, FakeConfig::default(), with_offset("host", 3_000)).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("a ahead by 3 s", SYNC_SECS, || in_sync_with_offset(&a, 3_000)).await;
    eventually("b on the room", SYNC_SECS, || b.synced()).await;
    // A drift report takes the offset out: the room sees a in sync.
    eventually("a reported in sync", 5, || {
        let s = snap(&b.handle);
        let me = snap(&a.handle).me;
        me.and_then(|me| s.progress.get(&me)?.drift_ms).is_some_and(|d| d.abs() < 300)
    })
    .await;
    server.shutdown().await;
}

/// A seek in my player moves the room to the same moment of the room's timeline.
#[tokio::test]
async fn a_seek_in_my_player_moves_the_room_without_the_offset() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host_with(&server, FakeConfig::default(), with_offset("host", 3_000)).await;
    let b = guest(&server, "bob", FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("a ahead by 3 s", SYNC_SECS, || in_sync_with_offset(&a, 3_000)).await;
    a.remote().user_seek(300_000);
    eventually("b jumped to 297 s", 5, || (296_500..299_000).contains(&b.remote().position_ms()))
        .await;
    eventually("both in sync", SYNC_SECS, || in_sync_with_offset(&a, 3_000) && b.synced()).await;
    server.shutdown().await;
}

/// Behind the room by more than it has played: my player waits at the start.
#[tokio::test]
async fn behind_the_start_my_player_waits_then_follows() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest_with(&server, "bob", FakeConfig::default(), with_offset("bob", -2_000)).await;
    add_and_play(&a, &["u1"]).await;
    eventually("the room 1 s in", 3, || a.handle.expected_position_ms().is_some_and(|p| p > 1_000))
        .await;
    let r = b.remote();
    assert!(r.paused() && r.position_ms() < 300, "b at {} ms", r.position_ms());
    assert!(is_playing(&a), "the room does not wait for b");
    eventually("b behind by 2 s", SYNC_SECS, || in_sync_with_offset(&b, -2_000)).await;
    server.shutdown().await;
}

/// Changed in Settings, the offset applies at once.
#[tokio::test]
async fn a_new_offset_applies_while_playing() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    // Playing is enough: 2 s is beyond the seek threshold, so the player jumps at once.
    // (Waiting until it is in sync first could take longer than any fixed wait on a slow
    // machine: a start lag of 200 ms closes at only 2 % speed.)
    eventually("playing", 5, || a.launcher.remote().is_some_and(|r| !r.paused())).await;
    a.send(UiCommand::SetOffset(2_000));
    eventually("a ahead by 2 s", SYNC_SECS, || in_sync_with_offset(&a, 2_000)).await;
    server.shutdown().await;
}

/// Waiting at the start for a negative offset, a Play in the player must not move the
/// room ahead by the rest of the offset; the player keeps waiting.
#[tokio::test]
async fn play_while_waiting_at_the_start_does_not_move_the_room() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    let b = guest_with(&server, "bob", FakeConfig::default(), with_offset("bob", -3_000)).await;
    add_and_play(&a, &["u1"]).await;
    eventually("the room 1 s in", 3, || a.handle.expected_position_ms().is_some_and(|p| p > 1_000))
        .await;
    assert!(b.remote().paused(), "b waits at the start");
    b.remote().user_pause(false);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let room = a.handle.expected_position_ms().unwrap();
    assert!(room < 2_500, "the room jumped to {room} ms");
    eventually("b waits again", 3, || b.remote().paused() && b.remote().position_ms() < 300).await;
    eventually("b behind by 3 s", SYNC_SECS, || in_sync_with_offset(&b, -3_000)).await;
    server.shutdown().await;
}

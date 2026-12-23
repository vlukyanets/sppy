//! A player that stops answering is treated as crashed: killed, started again, given the
//! item again; the client never freezes with it.

mod common;
mod support;

use common::*;
use sppy_client_core::api::UiCommand;
use sppy_player::fake::{FakeCmd, FakeConfig};
use support::*;

#[tokio::test]
async fn a_hung_player_is_restarted_and_the_room_does_not_wait_forever() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let a = host(&server, FakeConfig::default()).await;
    add_and_play(&a, &["u1"]).await;
    eventually("in sync", SYNC_SECS, || a.synced()).await;

    a.remote().hang(true);
    // The room pauses: the player is told to, and does not answer.
    a.send(UiCommand::Pause);
    eventually("relaunched", 12, || a.launcher.launches() == 2).await;
    eventually("the item loaded again", 5, || {
        a.remote().commands().iter().any(|c| matches!(c, FakeCmd::Load(_)))
    })
    .await;

    // The client kept working: the room plays again, and the new player with it.
    a.send(UiCommand::Play);
    eventually("in sync again", SYNC_SECS, || a.synced()).await;
    server.shutdown().await;
}

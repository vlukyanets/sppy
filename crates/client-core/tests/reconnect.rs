mod common;
mod support;

use std::path::Path;

use common::*;
use sppy_client_core::api::{ConnState, UiCommand};
use sppy_player::MediaSource;
use sppy_player::fake::{FakeCmd, FakeConfig};
use sppy_proto::*;
use sppy_server::{MediaRoot, ServerConfig};
use support::*;

fn last_url(p: &Peer) -> Option<String> {
    p.launcher.remote()?.commands().into_iter().rev().find_map(|c| match c {
        FakeCmd::Load(MediaSource::Url(u)) => Some(u),
        _ => None,
    })
}

/// The server forgot the session: the new one's token reaches the relay, and the URL the
/// player has keeps working, so the item is not loaded again.
#[tokio::test]
async fn streamed_file_keeps_its_url_after_server_restart() {
    let (dir, media) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(media.path().join("Movie.mkv"), vec![1u8; 10_000]).unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    let server = start_server(dir.path(), cfg.clone()).await;
    let addr = server.local_addr;
    let h = host(&server, FakeConfig::default()).await;
    let movie = sppy_server::library::file_id("Movies", Path::new("Movie.mkv"));
    h.send(UiCommand::PlaylistAdd(vec![Source::File { file_id: movie }]));
    eventually("streaming", 5, || last_url(&h).is_some()).await;
    let first = last_url(&h).unwrap();
    let loads = || h.remote().commands().iter().filter(|c| matches!(c, FakeCmd::Load(_))).count();
    let loaded = loads();

    server.shutdown().await;
    let server = start_server(dir.path(), ServerConfig { listen: addr, ..cfg }).await;
    // Until the app has joined the new server, its relay holds the old session's token.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    while reqwest::get(&first).await.unwrap().status() != 200 {
        assert!(tokio::time::Instant::now() < deadline, "the URL never worked again");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(snap(&h.handle).connection, ConnState::Connected);
    assert_eq!(last_url(&h).unwrap(), first);
    assert_eq!(loads(), loaded, "not loaded again");
    server.shutdown().await;
}

#[tokio::test]
async fn closed_player_not_reopened_after_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let proxy = Proxy::start(server.local_addr).await;
    let a = host(&server, FakeConfig::default()).await;
    let launcher = sppy_player::fake::FakeLauncher::new(FakeConfig::default());
    let handle = sppy_client_core::api::spawn_client(config("bob"), launcher.clone());
    let b = Peer { handle, launcher };
    b.send(UiCommand::Connect {
        address: format!("sppys://{}/{}#{}", proxy.addr, server.invite_token(), server.cert_pin),
        nickname: "bob".into(),
    });
    eventually("b connected", 5, || snap(&b.handle).connection == ConnState::Connected).await;
    add_and_play(&a, &["u1"]).await;
    eventually("b playing", SYNC_SECS, || b.synced()).await;
    b.remote().exit(Some(0));
    eventually("b closed", 3, || !snap(&b.handle).player_open).await;
    proxy.cut();
    eventually("b lost the connection", 10, || {
        matches!(snap(&b.handle).connection, ConnState::Reconnecting { .. })
    })
    .await;
    eventually("b back", 10, || snap(&b.handle).connection == ConnState::Connected).await;
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    assert_eq!(b.launcher.launches(), 1, "a player the user closed stays closed");
    server.shutdown().await;
}

/// The server's message of the day greets a join once, not every reconnect.
#[tokio::test]
async fn the_message_of_the_day_is_shown_once_per_join() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ServerConfig { motd: Some("Movie night at 9".into()), ..test_config() };
    let server = start_server(dir.path(), cfg).await;
    let proxy = Proxy::start(server.local_addr).await;
    let launcher = sppy_player::fake::FakeLauncher::new(FakeConfig::default());
    let handle = sppy_client_core::api::spawn_client(config("bob"), launcher.clone());
    handle
        .commands
        .send(UiCommand::Connect {
            address: format!(
                "sppys://{}/{}#{}",
                proxy.addr,
                server.invite_token(),
                server.cert_pin
            ),
            nickname: "bob".into(),
        })
        .unwrap();
    let mut b = Peer { handle, launcher };
    eventually("b connected", 5, || snap(&b.handle).connection == ConnState::Connected).await;
    proxy.cut();
    eventually("b lost the connection", 10, || {
        matches!(snap(&b.handle).connection, ConnState::Reconnecting { .. })
    })
    .await;
    eventually("b back", 10, || snap(&b.handle).connection == ConnState::Connected).await;
    let mut greetings = Vec::new();
    while let Ok(ev) = b.handle.events.try_recv() {
        if let sppy_client_core::api::UiEvent::Motd(text) = ev {
            greetings.push(text);
        }
    }
    assert_eq!(greetings, ["Movie night at 9"]);
    server.shutdown().await;
}

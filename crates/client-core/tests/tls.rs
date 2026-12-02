//! Links that pin the server's own certificate (`sppys://…/<token>#<pin>`): the session
//! and the media are encrypted and the server is the one the link names.

mod common;
mod support;

use common::*;
use sppy_client_core::api::{ConnState, UiCommand, UiEvent, spawn_client};
use sppy_player::MediaSource;
use sppy_player::fake::{FakeCmd, FakeConfig, FakeLauncher};
use sppy_proto::*;
use sppy_server::{MediaRoot, ServerConfig};
use support::*;

fn pinned_link(server: &sppy_server::ServerHandle, pin: &str) -> String {
    format!("sppys://{}/{}#{pin}", server.local_addr, server.invite_token())
}

#[tokio::test]
async fn a_pinned_link_connects_and_media_reach_the_player() {
    let dir = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    let movie: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(media.path().join("Movie.mkv"), &movie).unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    let server = start_server(dir.path(), cfg).await;
    let launcher = FakeLauncher::new(FakeConfig::default());
    let h = spawn_client(config("guest"), launcher.clone());
    let address = pinned_link(&server, &server.cert_pin);
    h.commands.send(UiCommand::Connect { address, nickname: "guest".into() }).unwrap();
    eventually("connected over TLS", 5, || snap(&h).connection == ConnState::Connected).await;

    let file_id = sppy_server::library::file_id("Movies", std::path::Path::new("Movie.mkv"));
    h.commands.send(UiCommand::PlaylistAdd(vec![Source::File { file_id }])).unwrap();
    let loaded = || {
        launcher.remote().and_then(|r| {
            r.commands().into_iter().find_map(|c| match c {
                FakeCmd::Load(MediaSource::Url(u)) => Some(u),
                _ => None,
            })
        })
    };
    eventually("the player got the file", 5, || loaded().is_some()).await;
    let url = loaded().unwrap();
    // The player reads plain HTTP from this machine; the app carries it over TLS.
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    let res = reqwest::get(&url).await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.bytes().await.unwrap(), movie);
    let part = reqwest::Client::new().get(&url).header("Range", "bytes=1000-1999").send().await;
    let part = part.unwrap();
    assert_eq!(part.status(), 206, "seeking works through it");
    assert_eq!(part.bytes().await.unwrap(), movie[1000..2000]);
    server.shutdown().await;
}

#[tokio::test]
async fn a_link_pinning_another_certificate_does_not_connect() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let h = spawn_client(config("guest"), FakeLauncher::new(FakeConfig::default()));
    let mut events = h.subscribe_events();
    let wrong = sppy_common::link::cert_pin(b"some other certificate");
    let address = pinned_link(&server, &wrong);
    h.commands.send(UiCommand::Connect { address, nickname: "guest".into() }).unwrap();
    let said = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(UiEvent::Error(text)) = events.recv().await {
                return text;
            }
        }
    })
    .await
    .expect("the app says why");
    assert!(said.contains("certificate") && said.contains("link"), "{said}");
    assert_ne!(snap(&h).connection, ConnState::Connected);
    server.shutdown().await;
}

/// A server that takes only encrypted links: a plain one is refused once, with a reason
/// that says what to do, and not retried for ever.
#[tokio::test]
async fn a_plain_link_to_an_encrypted_only_server_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let server =
        start_server(dir.path(), ServerConfig { allow_unencrypted: false, ..test_config() }).await;
    let h = spawn_client(config("guest"), FakeLauncher::new(FakeConfig::default()));
    let mut events = h.subscribe_events();
    let address = format!("sppy://{}/{}", server.local_addr, server.invite_token());
    h.commands.send(UiCommand::Connect { address, nickname: "guest".into() }).unwrap();
    let said = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(UiEvent::Error(text)) = events.recv().await {
                return text;
            }
        }
    })
    .await
    .expect("the app says why");
    assert!(said.contains("sppys://"), "{said}");
    eventually("given up", 3, || matches!(snap(&h).connection, ConnState::Rejected(_))).await;

    // The encrypted link works.
    let h = spawn_client(config("guest2"), FakeLauncher::new(FakeConfig::default()));
    let address = pinned_link(&server, &server.cert_pin);
    h.commands.send(UiCommand::Connect { address, nickname: "guest2".into() }).unwrap();
    eventually("connected over TLS", 5, || snap(&h).connection == ConnState::Connected).await;
    server.shutdown().await;
}

/// The app's own server with unencrypted connections off: the host gets in over TLS.
#[tokio::test]
async fn the_host_joins_an_encrypted_only_server_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let server =
        start_server(dir.path(), ServerConfig { allow_unencrypted: false, ..test_config() }).await;
    let h = spawn_client(config("host"), FakeLauncher::new(FakeConfig::default()));
    h.commands
        .send(UiCommand::BecomeHostConnect {
            listen: server.local_addr,
            host_token: server.host_token.clone(),
            nickname: "host".into(),
            pin: Some(server.cert_pin.clone()),
        })
        .unwrap();
    eventually("the host is in", 5, || snap(&h).connection == ConnState::Connected).await;
    server.shutdown().await;
}

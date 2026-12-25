mod common;

use common::*;
use sppy_proto::*;

#[tokio::test]
async fn state_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let (mut h, _) = TestClient::join(
        server.local_addr,
        Auth::Host { token: server.host_token.clone() },
        "host",
    )
    .await;
    h.send(ClientMsg::command(1, Action::SetControlMode { mode: ControlMode::HostOnly })).await;
    h.send(ClientMsg::command(
        2,
        Action::PlaylistAdd {
            sources: vec![
                Source::Url { url: "https://example.org/u1".into() },
                Source::Url { url: "https://example.org/u2".into() },
            ],
            after: None,
        },
    ))
    .await;
    h.send(ClientMsg::command(3, Action::Play { position_ms: None })).await;
    h.send(ClientMsg::command(4, Action::Seek { position_ms: 30_000 })).await;
    h.recv_until(|m| matches!(m, ServerMsg::Playback(p) if p.position_ms == 30_000)).await;
    let host_token = server.host_token.clone();
    server.shutdown().await;

    let server = start_server(dir.path(), test_config()).await;
    assert_eq!(server.host_token, host_token);
    let (_h, w) =
        TestClient::join(server.local_addr, Auth::Host { token: host_token }, "host").await;
    let urls: Vec<_> = w.playlist.iter().map(|i| i.source.clone()).collect();
    assert_eq!(
        urls,
        vec![
            Source::Url { url: "https://example.org/u1".into() },
            Source::Url { url: "https://example.org/u2".into() }
        ]
    );
    assert_eq!(w.room.control_mode, ControlMode::HostOnly);
    assert_eq!(w.playback.item_id, Some(ItemId(1)));
    assert!(!w.playback.wants_to_play());
    assert!((30_000..31_000).contains(&w.playback.position_ms), "{}", w.playback.position_ms);
    server.shutdown().await;
}

#[tokio::test]
async fn corrupt_state_renamed() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("state.json"), "{").unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let (_c, w) =
        TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "g")
            .await;
    assert!(w.playlist.is_empty());
    assert!(dir.path().join("state.json.bad").exists());
    assert!(!dir.path().join("state.json").exists());
    server.shutdown().await;
}

/// Text in another encoding (a file edited by hand, or damaged) is kept aside like any
/// other that cannot be read: the next save would write over it.
#[tokio::test]
async fn a_state_that_is_not_utf8_is_kept_aside() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("state.json"), b"{\"playlist\": \"\xff\xfe\"}").unwrap();
    let server = start_server(dir.path(), test_config()).await;
    server.shutdown().await;
    let kept = std::fs::read(dir.path().join("state.json.bad")).unwrap();
    assert!(kept.contains(&0xff));
}

/// A playlist saved by a server that made its file ids another way (an older version,
/// here: another key) still plays: its items find their files by fingerprint.
#[tokio::test]
async fn items_saved_with_ids_made_another_way_find_their_files() {
    let (dir, media) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(media.path().join("Movie.mkv"), b"movie").unwrap();
    let cfg = sppy_server::ServerConfig {
        media: vec![sppy_server::MediaRoot { name: "M".into(), path: media.path().into() }],
        ..test_config()
    };
    let server = start_server(dir.path(), cfg.clone()).await;
    let old = server.file_id(media.path(), std::path::Path::new("Movie.mkv"));
    let (mut h, _) =
        TestClient::join(server.local_addr, Auth::Host { token: server.host_token.clone() }, "h")
            .await;
    // Only an item with a fingerprint can be found again: add once the library has it.
    // The join brings the library; if the scan was not over yet, its own Library follows.
    h.recv_until(|m| {
        matches!(m, ServerMsg::Library { roots } if format!("{roots:?}").contains("Fingerprint"))
    })
    .await;
    let sources = vec![Source::File { file_id: old.clone() }];
    h.send(ClientMsg::command(1, Action::PlaylistAdd { sources, after: None })).await;
    h.recv_until(|m| matches!(m, ServerMsg::Playlist { items } if !items.is_empty())).await;
    server.shutdown().await;

    std::fs::remove_file(dir.path().join("library-key")).unwrap();
    let server = start_server(dir.path(), cfg).await;
    let new = server.file_id(media.path(), std::path::Path::new("Movie.mkv"));
    assert_ne!(new, old);
    let (mut h, w) =
        TestClient::join(server.local_addr, Auth::Host { token: server.host_token.clone() }, "h")
            .await;
    // Found once the fingerprints are known: before the join, or after it.
    let found = Source::File { file_id: new };
    if w.playlist[0].source != found {
        h.recv_until(|m| matches!(m, ServerMsg::Playlist { items } if items[0].source == found))
            .await;
    }
    server.shutdown().await;
}

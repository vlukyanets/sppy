mod common;
mod support;

use common::*;
use sppy_client_core::api::UiCommand;
use sppy_player::MediaSource;
use sppy_player::fake::{FakeCmd, FakeConfig};
use sppy_proto::*;
use sppy_server::{MediaRoot, ServerConfig};
use support::*;

#[tokio::test]
async fn file_item_streams_from_server() {
    let dir = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    std::fs::write(media.path().join("Movie.mkv"), vec![7u8; 4096]).unwrap();
    std::fs::write(media.path().join("Movie.srt"), b"sub").unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    let server = start_server(dir.path(), cfg).await;
    let h = host(&server, FakeConfig::default()).await;
    h.send(UiCommand::GetLibrary);
    eventually("library", 5, || snap(&h.handle).library.is_some()).await;
    let lib = snap(&h.handle).library.unwrap();
    let LibraryNode::Dir { children, .. } = &lib[0] else { panic!() };
    let LibraryNode::File { file_id, .. } = &children[0] else { panic!() };
    h.send(UiCommand::PlaylistAdd(vec![Source::File { file_id: file_id.clone() }]));

    // Through the app's relay, which fetches it over TLS.
    let path = format!("/media/{}", file_id.0);
    let loaded = || {
        h.launcher.remote().and_then(|r| {
            r.commands().into_iter().find_map(|c| match c {
                FakeCmd::Load(MediaSource::Url(u))
                    if u.starts_with("http://127.0.0.1:") && u.contains(&path) =>
                {
                    Some(u)
                }
                _ => None,
            })
        })
    };
    eventually("file loaded from server", 5, || loaded().is_some()).await;
    let url = loaded().unwrap();
    let res = reqwest::get(&url).await.unwrap();
    assert_eq!(res.status(), 200, "{url}");
    assert_eq!(res.bytes().await.unwrap().len(), 4096);
    let subs: Vec<_> = h
        .remote()
        .commands()
        .into_iter()
        .filter(|c| matches!(c, FakeCmd::SubAdd(MediaSource::Url(u)) if u.contains("/sub/")))
        .collect();
    assert_eq!(subs.len(), 1);
    // The player's URLs carry no session token (players show them in titles, OSD and
    // logs): the relay adds it to its requests.
    for c in h.remote().commands() {
        if let FakeCmd::Load(MediaSource::Url(u)) | FakeCmd::SubAdd(MediaSource::Url(u)) = c {
            assert!(!u.contains('?'), "{u}");
        }
    }
    // Without the relay's key in the path it answers nothing: other programs on this
    // computer cannot use it.
    let media_at = url.find("/media/").unwrap();
    let key_at = url[..media_at].rfind('/').unwrap();
    let without_key = format!("{}{}", &url[..key_at], &url[media_at..]);
    assert_eq!(reqwest::get(&without_key).await.unwrap().status(), 404, "{without_key}");
    eventually("progress reported as stream", 5, || {
        snap(&h.handle).progress.values().any(|p| p.delivery == Delivery::Stream)
    })
    .await;
    server.shutdown().await;
}

#[tokio::test]
async fn preferred_subtitle_language_is_added_first() {
    let dir = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    std::fs::write(media.path().join("Movie.mkv"), vec![7u8; 1024]).unwrap();
    std::fs::write(media.path().join("Movie.en.srt"), b"en").unwrap();
    std::fs::write(media.path().join("Movie.ru.srt"), b"ru").unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    let server = start_server(dir.path(), cfg).await;
    let mut client_cfg =
        sppy_client_core::config::ClientConfig { nickname: "host".into(), ..Default::default() };
    client_cfg.player.subtitle_languages = vec!["ru".into()];
    let h = host_with(&server, FakeConfig::default(), client_cfg).await;
    let movie = sppy_server::library::file_id("Movies", std::path::Path::new("Movie.mkv"));
    h.send(UiCommand::PlaylistAdd(vec![Source::File { file_id: movie }]));
    eventually("subtitles added", 5, || {
        h.launcher.remote().is_some_and(|r| {
            r.commands().iter().filter(|c| matches!(c, FakeCmd::SubAdd(_))).count() == 2
        })
    })
    .await;
    let playlist = snap(&h.handle).playlist;
    let ru = playlist[0].subtitles.iter().find(|s| s.label.as_deref() == Some("ru")).unwrap().index;
    let first = h.remote().commands().into_iter().find_map(|c| match c {
        FakeCmd::SubAdd(MediaSource::Url(u)) => Some(u),
        _ => None,
    });
    assert!(first.unwrap().ends_with(&format!("/sub/{ru}")));
    server.shutdown().await;
}

#[tokio::test]
async fn vobsub_is_given_to_the_player_as_a_local_idx_with_its_sub() {
    let dir = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    std::fs::write(media.path().join("Movie.mkv"), vec![7u8; 1024]).unwrap();
    std::fs::write(media.path().join("Movie.idx"), b"index").unwrap();
    std::fs::write(media.path().join("Movie.sub"), b"subpictures").unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    let server = start_server(dir.path(), cfg).await;
    let client_cfg = sppy_client_core::config::ClientConfig {
        nickname: "host".into(),
        cache_dir: Some(cache.path().to_path_buf()),
        ..Default::default()
    };
    let h = host_with(&server, FakeConfig::default(), client_cfg).await;
    let movie = sppy_server::library::file_id("Movies", std::path::Path::new("Movie.mkv"));
    h.send(UiCommand::PlaylistAdd(vec![Source::File { file_id: movie }]));
    let idx_path = || {
        h.launcher.remote().and_then(|r| {
            r.commands().into_iter().find_map(|c| match c {
                FakeCmd::SubAdd(MediaSource::Path(p)) => Some(p),
                _ => None,
            })
        })
    };
    eventually("vobsub added as a local file", 5, || idx_path().is_some()).await;
    let idx = idx_path().unwrap();
    assert_eq!(idx.extension().unwrap(), "idx");
    assert_eq!(std::fs::read(&idx).unwrap(), b"index");
    assert_eq!(std::fs::read(idx.with_extension("sub")).unwrap(), b"subpictures");
    assert!(
        h.remote().commands().iter().any(|c| matches!(c, FakeCmd::Load(MediaSource::Url(_)))),
        "the video itself is still streamed"
    );
    server.shutdown().await;
}

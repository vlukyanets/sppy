mod common;
mod support;

use std::path::{Path, PathBuf};

use common::*;
use sppy_client_core::api::{UiCommand, UiEvent};
use sppy_client_core::config::{ClientConfig, DeliveryMode};
use sppy_player::MediaSource;
use sppy_player::fake::{FakeCmd, FakeConfig};
use sppy_proto::*;
use sppy_server::{MediaRoot, ServerConfig, ServerHandle};
use support::*;

/// Starts like no text does: the relay passes no text on as a video.
const NEXT: &[u8] = b"\x1A\x45\xDF\xA3\0next file";

fn data() -> Vec<u8> {
    video((0..50_000u32).map(|i| (i % 253) as u8).collect())
}

async fn media_server(dir: &Path, media: &Path) -> ServerHandle {
    std::fs::write(media.join("Movie.mkv"), data()).unwrap();
    std::fs::write(media.join("Movie.srt"), b"sub").unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.to_path_buf() }],
        ..test_config()
    };
    start_server(dir, cfg).await
}

/// A server with the movie, which is complete in the cache already.
async fn cached_only(dir: &Path, media: &Path, cache: &Path) -> ServerHandle {
    let server = media_server(dir, media).await;
    std::fs::create_dir_all(cache.join("media")).unwrap();
    std::fs::write(cache.join("media").join(&movie(&server, media).0), data()).unwrap();
    server
}

fn preload_config(cache: &Path) -> ClientConfig {
    ClientConfig {
        nickname: "host".into(),
        mode: DeliveryMode::Preload,
        cache_dir: Some(cache.to_path_buf()),
        download_backoff_ms: vec![10; 5],
        ..ClientConfig::default()
    }
}

fn movie(server: &ServerHandle, media: &Path) -> FileId {
    server.file_id(media, Path::new("Movie.mkv"))
}

fn loaded_path(p: &Peer) -> Option<PathBuf> {
    p.launcher.remote()?.commands().into_iter().find_map(|c| match c {
        FakeCmd::Load(MediaSource::Path(p)) => Some(p),
        _ => None,
    })
}

#[tokio::test]
async fn preload_mode_loads_local_file_after_download() {
    let (dir, media, cache) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let server = media_server(dir.path(), media.path()).await;
    let h = host_with(&server, FakeConfig::default(), preload_config(cache.path())).await;
    h.send(UiCommand::PlaylistAdd(vec![Source::File { file_id: movie(&server, media.path()) }]));
    eventually("local file loaded", 5, || loaded_path(&h).is_some()).await;
    let path = loaded_path(&h).unwrap();
    assert_eq!(path, cache.path().join("media").join(&movie(&server, media.path()).0));
    assert_eq!(std::fs::read(&path).unwrap(), data());
    eventually("subtitle added", 5, || {
        h.remote().commands().iter().any(|c| matches!(c, FakeCmd::SubAdd(MediaSource::Path(_))))
    })
    .await;
    eventually("delivery is local", 5, || {
        snap(&h.handle).progress.values().any(|p| p.delivery == Delivery::Local)
    })
    .await;
    eventually("hold released", 5, || snap(&h.handle).playback.is_some_and(|p| p.wait().is_none()))
        .await;
    server.shutdown().await;
}

#[tokio::test]
async fn preload_uses_completed_cache_entry() {
    let (dir, media, cache) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let server = cached_only(dir.path(), media.path(), cache.path()).await;
    let h = host_with(&server, FakeConfig::default(), preload_config(cache.path())).await;
    h.send(UiCommand::PlaylistAdd(vec![Source::File { file_id: movie(&server, media.path()) }]));
    eventually("cached file loaded", 5, || loaded_path(&h).is_some()).await;
    assert_eq!(std::fs::read(loaded_path(&h).unwrap()).unwrap(), data());
    server.shutdown().await;
}

#[tokio::test]
async fn preload_failure_falls_back_to_stream() {
    let (dir, media, cache) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let server = media_server(dir.path(), media.path()).await;
    // A directory where the .part file should go makes every attempt fail.
    std::fs::create_dir_all(
        cache.path().join("media").join(format!("{}.part", movie(&server, media.path()).0)),
    )
    .unwrap();
    let h = host_with(&server, FakeConfig::default(), preload_config(cache.path())).await;
    let mut events = h.handle.subscribe_events();
    h.send(UiCommand::PlaylistAdd(vec![Source::File { file_id: movie(&server, media.path()) }]));
    let streamed = || {
        h.launcher.remote().is_some_and(|r| {
            r.commands()
                .iter()
                .any(|c| matches!(c, FakeCmd::Load(MediaSource::Url(u)) if u.contains("/media/")))
        })
    };
    eventually("fell back to stream", 5, streamed).await;
    eventually("delivery is stream", 5, || {
        snap(&h.handle).progress.values().any(|p| p.delivery == Delivery::Stream)
    })
    .await;
    let mut saw_notice = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while !saw_notice && tokio::time::Instant::now() < deadline {
        if let Ok(Ok(UiEvent::Notice(t))) =
            tokio::time::timeout(std::time::Duration::from_millis(200), events.recv()).await
        {
            saw_notice = t.contains("download failed");
        }
    }
    assert!(saw_notice, "everyone sees the fallback notice");
    server.shutdown().await;
}

/// A copy in the cache under the next item's id that is not its file (the host replaced
/// the file, or it came from another server) does not stop the prefetch.
#[tokio::test]
async fn a_stale_copy_of_the_next_item_is_fetched_again() {
    let (dir, media, cache) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(media.path().join("Next.mkv"), NEXT).unwrap();
    let server = media_server(dir.path(), media.path()).await;
    let next = server.file_id(media.path(), Path::new("Next.mkv"));
    let next_path = cache.path().join("media").join(&next.0);
    std::fs::create_dir_all(next_path.parent().unwrap()).unwrap();
    std::fs::write(&next_path, b"what it was").unwrap();
    let h = host_with(&server, FakeConfig::default(), preload_config(cache.path())).await;
    // The item must carry its fingerprint: add once the library has them. The join brings
    // the library; if the scan was not over yet, its own Library follows.
    eventually("library fingerprinted", 5, || {
        format!("{:?}", snap(&h.handle).library).matches("Fingerprint").count() == 2
    })
    .await;
    h.send(UiCommand::PlaylistAdd(vec![
        Source::File { file_id: movie(&server, media.path()) },
        Source::File { file_id: next },
    ]));
    eventually("next item fetched again", 5, || std::fs::read(&next_path).is_ok_and(|b| b == NEXT))
        .await;
    server.shutdown().await;
}

#[tokio::test]
async fn prefetches_next_item_and_clear_cache_keeps_playlist_files() {
    let (dir, media, cache) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(media.path().join("Next.mkv"), NEXT).unwrap();
    let server = media_server(dir.path(), media.path()).await;
    let next = server.file_id(media.path(), Path::new("Next.mkv"));
    let h = host_with(&server, FakeConfig::default(), preload_config(cache.path())).await;
    h.send(UiCommand::PlaylistAdd(vec![
        Source::File { file_id: movie(&server, media.path()) },
        Source::File { file_id: next.clone() },
    ]));
    let next_path = cache.path().join("media").join(&next.0);
    eventually("next item prefetched", 5, || next_path.is_file()).await;
    assert_eq!(std::fs::read(&next_path).unwrap(), NEXT);
    eventually("cache usage reported", 5, || snap(&h.handle).local.cache_used_bytes > 50_000).await;

    // Files of the playlist survive "Clear cache"; others are deleted.
    h.send(UiCommand::ClearCache);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(next_path.is_file());
    h.send(UiCommand::PlaylistRemove(ItemId(2)));
    eventually("item removed", 5, || snap(&h.handle).playlist.len() == 1).await;
    h.send(UiCommand::ClearCache);
    eventually("next deleted", 5, || !next_path.exists()).await;
    assert!(cache.path().join("media").join(&movie(&server, media.path()).0).is_file());
    server.shutdown().await;
}

#[tokio::test]
async fn stream_mode_uses_a_completed_cache_entry() {
    let (dir, media, cache) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let server = cached_only(dir.path(), media.path(), cache.path()).await;
    let config = ClientConfig { mode: DeliveryMode::Stream, ..preload_config(cache.path()) };
    let h = host_with(&server, FakeConfig::default(), config).await;
    h.send(UiCommand::PlaylistAdd(vec![Source::File { file_id: movie(&server, media.path()) }]));
    eventually("cached file loaded", 5, || loaded_path(&h).is_some()).await;
    assert_eq!(
        loaded_path(&h).unwrap(),
        cache.path().join("media").join(&movie(&server, media.path()).0)
    );
    server.shutdown().await;
}

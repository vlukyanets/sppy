//! A proxy set for the whole system. In a program of its own: the setting is in the
//! environment, which other tests would see too.

mod common;
mod support;

use std::path::Path;

use common::*;
use sppy_client_core::api::UiCommand;
use sppy_client_core::config::{ClientConfig, DeliveryMode};
use sppy_player::fake::FakeConfig;
use sppy_proto::Source;
use sppy_server::{MediaRoot, ServerConfig};
use support::*;

/// The connection to the server does not go through it, so neither do the server's media:
/// it may not reach the server, and would learn the relay's key.
#[tokio::test]
async fn media_do_not_go_through_a_proxy() {
    let proxy = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = format!("http://{}", proxy.local_addr().unwrap());
    // SAFETY: the only test of this program, on its only thread so far.
    unsafe {
        for name in ["no_proxy", "NO_PROXY"] {
            std::env::remove_var(name);
        }
        for name in ["http_proxy", "https_proxy", "HTTPS_PROXY", "all_proxy"] {
            std::env::set_var(name, &address);
        }
    }
    let (dir, media, cache) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(media.path().join("Movie.mkv"), video(vec![0; 50_000])).unwrap();
    let server = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    let server = start_server(dir.path(), server).await;
    let file_id = server.file_id(media.path(), Path::new("Movie.mkv"));
    let config = ClientConfig {
        nickname: "host".into(),
        mode: DeliveryMode::Preload,
        cache_dir: Some(cache.path().to_path_buf()),
        ..ClientConfig::default()
    };
    let h = host_with(&server, FakeConfig::default(), config).await;
    h.send(UiCommand::PlaylistAdd(vec![Source::File { file_id: file_id.clone() }]));
    let copy = cache.path().join("media").join(&file_id.0);
    tokio::select! {
        _ = eventually("downloaded", 10, || copy.exists()) => {}
        _ = proxy.accept() => panic!("the proxy was asked"),
    }
    server.shutdown().await;
}

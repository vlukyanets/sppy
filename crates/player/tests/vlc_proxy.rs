//! A proxy set for the whole system, with a real VLC 3 (skipped when it is not installed). In
//! a program of its own: the setting is in the environment, which other tests would see too.
#![cfg(unix)]

use std::time::Duration;

use sppy_player::vlc::{VlcConfig, VlcLauncher};
use sppy_player::{MediaSource, Player, PlayerCmd, PlayerLauncher};

/// See `mpv_does_not_ask_a_proxy_for_what_is_on_this_computer`. VLC leaves the choice to
/// libproxy's program `proxy`, and without that one it knows no exceptions.
#[tokio::test]
async fn vlc_does_not_ask_a_proxy_for_what_is_on_this_computer() {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let Some(vlc) = std::env::split_paths(&path).map(|d| d.join("vlc")).find(|p| p.is_file())
    else {
        eprintln!("vlc not found, skipping");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let proxy = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    for (case, path) in [("as installed", path), ("without `proxy`", dir.path().into())] {
        // SAFETY: the only test of this program, and nothing else reads the environment now.
        unsafe {
            std::env::set_var("http_proxy", format!("http://{}", proxy.local_addr().unwrap()));
            std::env::remove_var("no_proxy");
            std::env::remove_var("NO_PROXY");
            std::env::set_var("PATH", path);
        }
        let relay = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let cfg = VlcConfig {
            path: vlc.clone(),
            headless: true,
            isolated_home: Some(dir.path().join("home")),
            ..VlcConfig::default()
        };
        let mut p = VlcLauncher::new(cfg).launch().await.expect("launch vlc");
        let url = format!("http://{}/a.mkv", relay.local_addr().unwrap());
        p.run(PlayerCmd::Load { media: MediaSource::Url(url), subtitles: vec![] }).await.unwrap();
        let asked = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                _ = proxy.accept() => "the proxy",
                _ = relay.accept() => "the relay",
            }
        });
        assert_eq!(asked.await.expect("nobody was asked"), "the relay", "{case}");
    }
}

//! The whole app in a test: a real window state and UI, no session, server or player
//! behind it. The test reads the commands the app sends and sets the snapshot it shows.

use std::time::{Duration, Instant};

use egui_kittest::Harness;
use sppy_client_core::api::{ClientHandle, DetachedEnds, UiCommand};
use sppy_client_core::config::{ClientConfig, ClientPaths};
use sppy_player::any::AnyLauncher;

use crate::app::SppyApp;

pub struct TestApp {
    pub harness: Harness<'static, SppyApp>,
    pub ends: DetachedEnds,
    /// Config, data and the embedded server's files live here.
    _home: tempfile::TempDir,
}

/// A config whose embedded server would listen on a free local port.
pub fn config() -> ClientConfig {
    let mut c = ClientConfig::default();
    c.host.listen = "127.0.0.1:0".parse().expect("a socket address");
    c
}

pub fn app(config: ClientConfig) -> TestApp {
    app_asking(config, "http://127.0.0.1:9/never-asked".into())
}

/// [`app`] whose update check asks `update_url` instead of GitHub.
pub fn app_asking(config: ClientConfig, update_url: String) -> TestApp {
    let home = tempfile::tempdir().expect("temp dir");
    let paths = ClientPaths::under(home.path());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");
    let (handle, ends) = ClientHandle::detached();
    let launcher = AnyLauncher::new(config.player_setup());
    let mut harness = Harness::builder()
        .with_size([980.0, 640.0])
        // Symbols such as ⚙ come from the system's fonts, which the app gets from eframe
        // and a test has not.
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            let mut app = SppyApp::new(cc, rt, handle, launcher, config, paths, None);
            app.update_url = update_url;
            app
        });
    harness.run();
    TestApp { harness, ends, _home: home }
}

impl TestApp {
    /// The commands sent since the last call.
    pub fn sent(&mut self) -> Vec<UiCommand> {
        std::iter::from_fn(|| self.ends.commands.try_recv().ok()).collect()
    }

    /// Run frames until `label` is on screen (work in the background may need a moment).
    pub fn wait_for_label(&mut self, label: &str) {
        use egui_kittest::kittest::Queryable;
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.harness.query_by_label_contains(label).is_none() {
            assert!(Instant::now() < deadline, "timed out waiting for {label:?}");
            self.harness.step();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Run frames until the app sends a command `pick` takes (work in the background,
    /// such as starting the embedded server, may need a moment).
    pub fn wait_for<T>(&mut self, what: &str, mut pick: impl FnMut(&UiCommand) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.harness.step();
            if let Some(found) = self.sent().iter().find_map(&mut pick) {
                return found;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// A web server answering every request with `body` (200, JSON); its URL and how many
/// requests it got.
pub fn http_answering(
    body: &'static str,
) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/latest", listener.local_addr().expect("address"));
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = hits.clone();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(reply.as_bytes());
        }
    });
    (url, hits)
}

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
        .build_eframe(move |cc| SppyApp::new(cc, rt, handle, launcher, config, paths, None));
    harness.run();
    TestApp { harness, ends, _home: home }
}

impl TestApp {
    /// The commands sent since the last call.
    pub fn sent(&mut self) -> Vec<UiCommand> {
        std::iter::from_fn(|| self.ends.commands.try_recv().ok()).collect()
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

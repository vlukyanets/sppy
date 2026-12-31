//! The whole app in a test: a real window state and UI, no session, server or player
//! behind it. The test reads the commands the app sends and sets the snapshot it shows.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui_kittest::Harness;
use sppy_client_core::api::{ClientHandle, ConnState, DetachedEnds, Snapshot, UiCommand};
use sppy_client_core::config::{ClientConfig, ClientPaths};
use sppy_player::any::AnyLauncher;
use sppy_proto::*;

use crate::app::SppyApp;
use crate::picker::Pick;

pub struct TestApp {
    pub harness: Harness<'static, SppyApp>,
    pub ends: DetachedEnds,
    /// The installers the app started (the updater of a test records them instead).
    pub launched: Arc<Mutex<Vec<PathBuf>>>,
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

/// [`app`] whose update check asks `update_url` instead of GitHub. It is an install that
/// updates itself, as the Windows installer makes it, with the installer recorded in
/// [`TestApp::launched`] instead of started.
pub fn app_asking(config: ClientConfig, update_url: String) -> TestApp {
    build(config, update_url, true)
}

/// An app of an install that does not update itself (any but the Windows installer's).
pub fn app_without_updates(config: ClientConfig, update_url: String) -> TestApp {
    build(config, update_url, false)
}

fn build(config: ClientConfig, update_url: String, updates: bool) -> TestApp {
    let home = tempfile::tempdir().expect("temp dir");
    let launched = Arc::new(Mutex::new(Vec::new()));
    let record = launched.clone();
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
        // The app asks for a frame from another thread when it gets a snapshot. That may come
        // in the middle of a run, which then takes a few frames more than the default 4.
        .with_max_steps(20)
        .build_eframe(move |cc| {
            let update_dir = paths.cache_dir.join("update");
            let mut app = SppyApp::new(cc, rt, handle, launcher, config, paths, None);
            app.updates.url = update_url;
            app.updates.updater = updates.then(|| crate::updater::Updater {
                dir: update_dir,
                launch: Box::new(move |msi| {
                    record.lock().expect("not poisoned").push(msi.to_owned());
                    Ok(())
                }),
            });
            app
        });
    harness.run();
    TestApp { harness, ends, launched, _home: home }
}

/// In a room as its host with the id `me`, with `other` (id 2).
pub fn in_room(me: u64, other: &str) -> Snapshot {
    let person = |id, nickname: &str| Participant {
        is_host: id == me,
        can_control: true,
        status: PlayerReport::Ready,
        ..samples::participant(id, nickname)
    };
    Snapshot {
        connection: ConnState::Connected,
        me: Some(ParticipantId(me)),
        room: Some(samples::room(vec![person(me, "me"), person(2, other)])),
        ..Snapshot::default()
    }
}

/// How a test answers one window to pick a file or a folder: `None` closes it.
pub type Answer = tokio::sync::oneshot::Sender<Option<PathBuf>>;

impl TestApp {
    /// No window to pick a file is opened: the test gets what was to be picked, and answers.
    pub fn answer_picks(&mut self) -> tokio::sync::mpsc::UnboundedReceiver<(Pick, Answer)> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.harness.state_mut().picker.open = Box::new(move |pick| {
            let (answer, picked) = tokio::sync::oneshot::channel();
            let _ = tx.send((pick, answer));
            Box::pin(async move { picked.await.ok().flatten() })
        });
        rx
    }

    /// Show `snap`, as when the client core publishes it.
    pub fn show(&mut self, snap: Snapshot) {
        self.ends.state.send(snap).expect("the app watches it");
        self.harness.run();
    }

    pub fn become_host(&mut self) {
        let ctx = self.harness.ctx.clone();
        self.harness.state_mut().become_host(&ctx);
    }

    /// The commands sent since the last call.
    pub fn sent(&mut self) -> Vec<UiCommand> {
        std::iter::from_fn(|| self.ends.commands.try_recv().ok()).collect()
    }

    /// Turn the wheel over `at`, and wait until all has come to rest.
    pub fn scroll(&mut self, at: egui::Pos2, by: f32) {
        self.harness.hover_at(at);
        self.harness.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, by),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::NONE,
        });
        for _ in 0..60 {
            self.harness.step();
        }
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

    /// Run frames until an installer is started.
    pub fn wait_for_launch(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.launched.lock().expect("not poisoned").is_empty() {
            assert!(Instant::now() < deadline, "no installer was started");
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

/// A web server answering each path `files` lists (given the server's URL) with its
/// contents, 404 otherwise; its URL.
pub fn http_files(files: impl FnOnce(&str) -> Vec<(String, Vec<u8>)>) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    let files = files(&base);
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]);
            let path = request.split_whitespace().nth(1).unwrap_or("").to_owned();
            let (status, body) = match files.iter().find(|(p, _)| *p == path) {
                Some((_, body)) => ("200 OK", body.clone()),
                None => ("404 Not Found", Vec::new()),
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(head.as_bytes());
            let _ = s.write_all(&body);
        }
    });
    base
}

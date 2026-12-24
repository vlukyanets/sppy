#![allow(dead_code)]
//! Shared helpers for client-core integration tests.

use std::time::Duration;

use sppy_client_core::api::{ClientHandle, ConnState, Snapshot, UiCommand, spawn_client};
use sppy_client_core::config::ClientConfig;
use sppy_player::fake::{FakeConfig, FakeLauncher};

use sppy_proto::*;
use sppy_server::ServerHandle;

/// `bytes` starting like a Matroska file: the app takes nothing else from a server for a
/// video.
pub fn video(mut bytes: Vec<u8>) -> Vec<u8> {
    bytes[..4].copy_from_slice(b"\x1A\x45\xDF\xA3");
    bytes
}

/// Links of [`url`] play without asking.
pub fn config(nick: &str) -> ClientConfig {
    ClientConfig {
        nickname: nick.into(),
        trusted_sites: vec!["example.invalid".into()],
        ..ClientConfig::default()
    }
}

thread_local! {
    /// Recent sync observations of this test (each #[tokio::test] runs on its own thread),
    /// printed when a wait times out.
    static TRACE: std::cell::RefCell<std::collections::VecDeque<String>> = Default::default();
}

/// Note a sync observation, shown if a wait times out.
pub fn trace(line: String) {
    TRACE.with(|t| {
        let mut t = t.borrow_mut();
        t.push_back(line);
        while t.len() > 40 {
            t.pop_front();
        }
    });
}

/// How long to wait for a player to be in sync with the room. After a start or a jump a
/// player may land up to the reseek threshold (300 ms) off, which is closed at the
/// slowest speed correction (2 %, so 20 ms a second): 10 s on a machine slow enough to
/// land that far off. A fixed 5 s wait passed on a fast machine and failed on a busy one.
pub const SYNC_SECS: u64 = 20;

/// Poll the snapshot (and fakes) until `pred` holds.
pub async fn eventually(what: &str, secs: u64, mut pred: impl FnMut() -> bool) {
    let start = tokio::time::Instant::now();
    let deadline = start + Duration::from_secs(secs);
    while !pred() {
        if tokio::time::Instant::now() >= deadline {
            let recent = TRACE.with(|t| t.borrow().iter().cloned().collect::<Vec<_>>().join("\n"));
            panic!("timed out waiting for: {what}\nrecent sync observations:\n{recent}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub fn snap(h: &ClientHandle) -> Snapshot {
    h.state.borrow().clone()
}

pub struct Peer {
    pub handle: ClientHandle,
    pub launcher: FakeLauncher,
}

impl Peer {
    pub fn remote(&self) -> sppy_player::fake::FakeRemote {
        self.launcher.remote().expect("player launched")
    }
    pub fn send(&self, cmd: UiCommand) {
        self.handle.commands.send(cmd).unwrap();
    }
    /// Playing and within the dead band of the room position.
    pub fn synced(&self) -> bool {
        let Some(r) = self.launcher.remote() else { return false };
        let s = snap(&self.handle);
        let drift = self.handle.expected_position_ms().map(|e| r.position_ms() as i64 - e as i64);
        trace(format!(
            "p{:?} drift={drift:?} paused={} speed={:.4} pos={} offset={:?} hold={}",
            s.me.map(|m| m.0),
            r.paused(),
            r.speed(),
            r.position_ms(),
            s.server_offset_ms,
            s.playback.as_ref().is_some_and(|p| p.wait().is_some()),
        ));
        let band = sppy_sync::SyncParams::default().dead_band_ms as i64;
        !r.paused() && drift.is_some_and(|d| d.abs() <= band)
    }
    pub fn drift(&self) -> i64 {
        let expected = self.handle.expected_position_ms().expect("expected position") as i64;
        self.remote().position_ms() as i64 - expected
    }
}

pub async fn host(server: &ServerHandle, fake: FakeConfig) -> Peer {
    host_with(server, fake, config("host")).await
}

pub async fn host_with(server: &ServerHandle, fake: FakeConfig, cfg: ClientConfig) -> Peer {
    let launcher = FakeLauncher::new(fake);
    let nickname = cfg.nickname.clone();
    let handle = spawn_client(cfg, launcher.clone());
    handle
        .commands
        .send(UiCommand::BecomeHostConnect {
            listen: server.local_addr,
            host_token: server.host_token.clone(),
            nickname,
            pin: server.cert_pin.clone(),
        })
        .unwrap();
    let p = Peer { handle, launcher };
    eventually("host connected", 5, || snap(&p.handle).connection == ConnState::Connected).await;
    p
}

pub async fn guest(server: &ServerHandle, nick: &str, fake: FakeConfig) -> Peer {
    guest_with(server, nick, fake, config(nick)).await
}

pub async fn guest_with(
    server: &ServerHandle,
    nick: &str,
    fake: FakeConfig,
    cfg: ClientConfig,
) -> Peer {
    let launcher = FakeLauncher::new(fake);
    let handle = spawn_client(cfg, launcher.clone());
    let address =
        format!("sppys://{}/{}#{}", server.local_addr, server.invite_token(), server.cert_pin);
    handle.commands.send(UiCommand::Connect { address, nickname: nick.into() }).unwrap();
    let p = Peer { handle, launcher };
    eventually("guest connected", 5, || snap(&p.handle).connection == ConnState::Connected).await;
    p
}

pub fn url(u: &str) -> Source {
    Source::Url { url: format!("https://example.invalid/{u}") }
}

pub fn is_playing(p: &Peer) -> bool {
    snap(&p.handle).playback.is_some_and(|pb| pb.is_playing())
}

pub async fn add_and_play(h: &Peer, urls: &[&str]) {
    h.send(UiCommand::PlaylistAdd(urls.iter().map(|u| url(u)).collect()));
    eventually("item ready (hold released)", 5, || {
        snap(&h.handle).playback.is_some_and(|pb| pb.item_id.is_some() && pb.wait().is_none())
    })
    .await;
    h.send(UiCommand::Play);
    eventually("room playing", 5, || is_playing(h)).await;
}

/// Serves `app` over TLS with a certificate of its own, as sppy-server does, for stand-in
/// servers: (its address, the pin of its certificate).
pub async fn serve_tls(app: axum::Router) -> (std::net::SocketAddr, String) {
    use hyper_util::rt::TokioIo;
    use hyper_util::service::TowerToHyperService;
    let dir = tempfile::tempdir().unwrap();
    let tls = sppy_server::tls::load_or_create(dir.path()).unwrap();
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let mut listener = sppy_server::tls::Listener::new(tcp, tls.acceptor, 0).unwrap();
    tokio::spawn(async move {
        loop {
            let (io, _) = listener.accept().await;
            let service = TowerToHyperService::new(app.clone());
            let conn = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(io), service)
                .with_upgrades();
            tokio::spawn(conn);
        }
    });
    (addr, tls.pin)
}

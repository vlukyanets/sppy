//! Two clients with real (headless) mpv instances stay in sync. Skipped without mpv.
//!
//! A real-time measurement, not a unit test: on shared CI machines the result depends on
//! the neighbours' load, so it runs only by hand:
//! `cargo test -p sppy-client-core --test real_mpv -- --ignored --nocapture`.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use sppy_client_core::api::{ClientHandle, ConnState, UiCommand, spawn_client};
use sppy_client_core::config::ClientConfig;
use sppy_player::mpv::{MpvConfig, MpvLauncher};
use sppy_proto::Source;

fn make_clip(dir: &Path, secs: u32) -> Option<PathBuf> {
    let out = dir.join("clip.mkv");
    let ok = std::process::Command::new("mpv")
        .args(["--no-config", "--no-terminal", "--ao=null", "--of=matroska", "--ovc=mpeg4"])
        .arg(format!("av://lavfi:testsrc=duration={secs}:size=160x120:rate=25"))
        .arg(format!("--o={}", out.display()))
        .status()
        .is_ok_and(|s| s.success());
    ok.then_some(out)
}

fn drift(h: &ClientHandle) -> Option<i64> {
    let pos = h.state.borrow().player_position_ms? as i64;
    Some(pos - h.expected_position_ms()? as i64)
}

async fn wait(what: &str, secs: u64, pred: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while !pred() {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real-time measurement with real mpv: run by hand"]
async fn two_real_mpv_clients_stay_in_sync() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make_clip(dir.path(), 60) else {
        eprintln!("mpv not available or cannot encode, skipping");
        return;
    };
    let cfg = sppy_server::ServerConfig {
        media: vec![sppy_server::MediaRoot {
            name: "Clips".into(),
            path: dir.path().to_path_buf(),
        }],
        ..test_config()
    };
    let server = start_server(&dir.path().join("server"), cfg).await;
    let file_id = server.file_id(dir.path(), Path::new("clip.mkv"));
    let _ = &clip;
    let launcher = MpvLauncher::new(MpvConfig { headless: true, ..MpvConfig::default() });
    let cfg = |nick: &str| ClientConfig { nickname: nick.into(), ..ClientConfig::default() };
    let a = spawn_client(cfg("a"), launcher.clone());
    let b = spawn_client(cfg("b"), launcher);
    a.commands
        .send(UiCommand::BecomeHostConnect {
            listen: server.local_addr,
            host_token: server.host_token.clone(),
            nickname: "a".into(),
            pin: server.cert_pin.clone(),
        })
        .unwrap();
    let invite =
        format!("sppys://{}/{}#{}", server.local_addr, server.invite_token(), server.cert_pin);
    b.commands.send(UiCommand::Connect { address: invite, nickname: "b".into() }).unwrap();
    wait("connected", 10, || {
        a.state.borrow().connection == ConnState::Connected
            && b.state.borrow().connection == ConnState::Connected
    })
    .await;
    a.commands.send(UiCommand::PlaylistAdd(vec![Source::File { file_id }])).unwrap();
    wait("ready", 10, || {
        a.state
            .borrow()
            .playback
            .as_ref()
            .is_some_and(|p| p.item_id.is_some() && p.wait().is_none())
    })
    .await;
    a.commands.send(UiCommand::Play).unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    let mut worst = 0;
    for _ in 0..40 {
        let (da, db) = (drift(&a).expect("a position"), drift(&b).expect("b position"));
        worst = worst.max(da.abs()).max(db.abs());
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    eprintln!("real mpv worst drift: {worst} ms");
    let band = sppy_sync::SyncParams::default().dead_band_ms as i64;
    assert!(worst <= band, "worst drift {worst} ms");
    // A seek from b reaches a.
    b.commands.send(UiCommand::Seek(40_000)).unwrap();
    wait("a jumped", 5, || a.state.borrow().player_position_ms.is_some_and(|p| p >= 40_000)).await;
    server.shutdown().await;
}

/// Pausing and resuming in mpv itself (as a person does, here by a script): the room
/// resumes where it paused. mpv reports no position while paused, so a resume computed
/// from its last report jumped ahead by the length of the pause.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real-time check with real mpv: run by hand"]
async fn a_pause_in_real_mpv_resumes_where_it_paused() {
    let dir = tempfile::tempdir().unwrap();
    let Some(_clip) = make_clip(dir.path(), 60) else {
        eprintln!("mpv not available or cannot encode, skipping");
        return;
    };
    let script = dir.path().join("press.lua");
    std::fs::write(
        &script,
        r#"local done = false
mp.observe_property("time-pos", "number", function(_, t)
  if not done and t and t >= 3 then
    done = true
    mp.set_property_bool("pause", true)
    mp.add_timeout(3, function() mp.set_property_bool("pause", false) end)
  end
end)
"#,
    )
    .unwrap();
    let cfg = sppy_server::ServerConfig {
        media: vec![sppy_server::MediaRoot { name: "Clips".into(), path: dir.path().into() }],
        ..test_config()
    };
    let server = start_server(&dir.path().join("server"), cfg).await;
    let file_id = server.file_id(dir.path(), Path::new("clip.mkv"));
    let launcher = MpvLauncher::new(MpvConfig {
        headless: true,
        extra_args: vec![format!("--script={}", script.display())],
        ..MpvConfig::default()
    });
    let a = spawn_client(ClientConfig { nickname: "a".into(), ..Default::default() }, launcher);
    a.commands
        .send(UiCommand::BecomeHostConnect {
            listen: server.local_addr,
            host_token: server.host_token.clone(),
            nickname: "a".into(),
            pin: server.cert_pin.clone(),
        })
        .unwrap();
    wait("connected", 10, || a.state.borrow().connection == ConnState::Connected).await;
    a.commands.send(UiCommand::PlaylistAdd(vec![Source::File { file_id }])).unwrap();
    let playback = || a.state.borrow().playback.clone();
    let room = |f: fn(&sppy_proto::PlaybackState) -> bool| playback().as_ref().is_some_and(f);
    wait("loaded", 10, || room(|p| p.item_id.is_some() && p.wait().is_none())).await;
    a.commands.send(UiCommand::Play).unwrap();
    wait("playing", 5, || room(|p| p.wants_to_play())).await;
    wait("paused in mpv", 15, || room(|p| !p.wants_to_play())).await;
    let paused_at = playback().unwrap().position_ms;
    wait("resumed in mpv", 10, || room(|p| p.wants_to_play())).await;
    let resumed_at = playback().unwrap().position_ms;
    eprintln!("paused at {paused_at} ms, resumed at {resumed_at} ms");
    assert!(resumed_at < paused_at + 1000, "paused at {paused_at} ms, resumed at {resumed_at} ms");
    server.shutdown().await;
}

/// With an offset, real mpv keeps that far ahead of the room, as steadily as without.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real-time measurement with real mpv: run by hand"]
async fn real_mpv_keeps_its_offset() {
    let dir = tempfile::tempdir().unwrap();
    let Some(_clip) = make_clip(dir.path(), 60) else {
        eprintln!("mpv not available or cannot encode, skipping");
        return;
    };
    let cfg = sppy_server::ServerConfig {
        media: vec![sppy_server::MediaRoot { name: "Clips".into(), path: dir.path().into() }],
        ..test_config()
    };
    let server = start_server(&dir.path().join("server"), cfg).await;
    let file_id = server.file_id(dir.path(), Path::new("clip.mkv"));
    let launcher = MpvLauncher::new(MpvConfig { headless: true, ..MpvConfig::default() });
    let mut config = ClientConfig { nickname: "a".into(), ..ClientConfig::default() };
    config.player.offset_ms = 2_000;
    let a = spawn_client(config, launcher);
    a.commands
        .send(UiCommand::BecomeHostConnect {
            listen: server.local_addr,
            host_token: server.host_token.clone(),
            nickname: "a".into(),
            pin: server.cert_pin.clone(),
        })
        .unwrap();
    wait("connected", 10, || a.state.borrow().connection == ConnState::Connected).await;
    a.commands.send(UiCommand::PlaylistAdd(vec![Source::File { file_id }])).unwrap();
    wait("ready", 10, || {
        a.state
            .borrow()
            .playback
            .as_ref()
            .is_some_and(|p| p.item_id.is_some() && p.wait().is_none())
    })
    .await;
    a.commands.send(UiCommand::Play).unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    let mut worst = 0;
    for _ in 0..40 {
        let off = drift(&a).expect("a position") - 2_000;
        worst = worst.max(off.abs());
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    eprintln!("real mpv worst distance from the offset: {worst} ms");
    let band = sppy_sync::SyncParams::default().dead_band_ms as i64;
    assert!(worst <= band, "worst {worst} ms off the offset");
    let room = a.state.borrow().playback.clone().unwrap();
    assert!(room.wants_to_play(), "the room plays on");
    server.shutdown().await;
}

/// Real mpv plays on when it opens the next item, and says nothing of it: while the room
/// waits for the start, it must stand still all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real-time check with real mpv: run by hand"]
async fn real_mpv_stands_still_while_the_next_item_waits_for_its_start() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make_clip(dir.path(), 60) else {
        eprintln!("mpv not available or cannot encode, skipping");
        return;
    };
    std::fs::copy(&clip, dir.path().join("next.mkv")).unwrap();
    let seeks = dir.path().join("seeks");
    let script = dir.path().join("seeks.lua");
    std::fs::write(
        &script,
        format!(
            "mp.register_event('seek', function() local f = io.open('{}', 'a') f:write('x') \
             f:close() end)",
            seeks.display()
        ),
    )
    .unwrap();
    let cfg = sppy_server::ServerConfig {
        media: vec![sppy_server::MediaRoot { name: "Clips".into(), path: dir.path().into() }],
        ..test_config()
    };
    let server = start_server(&dir.path().join("server"), cfg).await;
    let launcher = MpvLauncher::new(MpvConfig {
        headless: true,
        extra_args: vec![format!("--script={}", script.display())],
        ..MpvConfig::default()
    });
    let a = spawn_client(ClientConfig { nickname: "a".into(), ..Default::default() }, launcher);
    // The ready check needs a second participant.
    let quiet = MpvLauncher::new(MpvConfig { headless: true, ..MpvConfig::default() });
    let b = spawn_client(ClientConfig { nickname: "b".into(), ..Default::default() }, quiet);
    a.commands
        .send(UiCommand::BecomeHostConnect {
            listen: server.local_addr,
            host_token: server.host_token.clone(),
            nickname: "a".into(),
            pin: server.cert_pin.clone(),
        })
        .unwrap();
    let invite =
        format!("sppys://{}/{}#{}", server.local_addr, server.invite_token(), server.cert_pin);
    b.commands.send(UiCommand::Connect { address: invite, nickname: "b".into() }).unwrap();
    wait("connected", 10, || {
        a.state.borrow().connection == ConnState::Connected
            && b.state.borrow().connection == ConnState::Connected
    })
    .await;
    let sources = ["clip.mkv", "next.mkv"]
        .map(|f| Source::File { file_id: server.file_id(dir.path(), Path::new(f)) });
    a.commands.send(UiCommand::PlaylistAdd(sources.into())).unwrap();
    a.commands.send(UiCommand::Play).unwrap();
    let position = || a.state.borrow().player_position_ms;
    wait("playing", 15, || position().is_some_and(|p| p > 2_000)).await;
    a.commands.send(UiCommand::SetReadyCheck(true)).unwrap();
    let next = a.state.borrow().playlist[1].item_id;
    a.commands.send(UiCommand::PlaylistSelect(next)).unwrap();
    let waits = || {
        let playback = a.state.borrow().playback.clone();
        playback.is_some_and(|p| p.item_id == Some(next) && p.wait().is_some())
    };
    wait("the next item open", 10, || waits() && position().is_some()).await;
    let count = || std::fs::read(&seeks).map_or(0, |s| s.len());
    let before = count();
    // Longer than the client gives a player to settle, several times over.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let (at, seeks) = (position(), count() - before);
    eprintln!("after 5 s of waiting: at {at:?}, sought {seeks} times");
    assert!(waits(), "nobody pressed Ready");
    assert!(seeks <= 1, "sought {seeks} times while it should stand still");
    server.shutdown().await;
}

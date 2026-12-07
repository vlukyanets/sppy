use std::time::Duration;

use sppy_player::mpv::{MpvConfig, MpvLauncher, MpvPlayer};
use sppy_player::{MediaSource, Player, PlayerEvent, PlayerLauncher};

const MEDIA: &str = "av://lavfi:testsrc=duration=10:size=320x240:rate=25";

fn mpv_available() -> bool {
    std::process::Command::new("mpv").arg("--version").output().is_ok_and(|o| o.status.success())
}

async fn launch() -> Option<MpvPlayer> {
    if !mpv_available() {
        eprintln!("mpv not found, skipping");
        return None;
    }
    let cfg = MpvConfig { headless: true, ..MpvConfig::default() };
    Some(MpvLauncher::new(cfg).launch().await.expect("launch mpv"))
}

async fn wait_for(
    p: &mut MpvPlayer,
    secs: u64,
    pred: impl Fn(&PlayerEvent) -> bool,
) -> PlayerEvent {
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            let ev = p.next_event().await.expect("player alive");
            if pred(&ev) {
                return ev;
            }
        }
    })
    .await
    .expect("event did not arrive in time")
}

async fn load(p: &mut MpvPlayer) -> PlayerEvent {
    p.load(MediaSource::Url(MEDIA.into()), vec![]).await.unwrap();
    wait_for(p, 10, |e| matches!(e, PlayerEvent::FileLoaded { .. })).await
}

/// Encode a short real file with mpv itself (lavfi sources have no duration).
fn make_clip(dir: &std::path::Path, secs: u32) -> Option<std::path::PathBuf> {
    let out = dir.join("clip.mkv");
    let ok = std::process::Command::new("mpv")
        .args(["--no-config", "--no-terminal", "--ao=null", "--of=matroska", "--ovc=mpeg4"])
        .arg(format!("av://lavfi:testsrc=duration={secs}:size=160x120:rate=10"))
        .arg(format!("--o={}", out.display()))
        .status()
        .is_ok_and(|s| s.success());
    ok.then_some(out)
}

#[tokio::test]
async fn mpv_load_reports_duration() {
    let Some(mut p) = launch().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make_clip(dir.path(), 3) else {
        eprintln!("mpv cannot encode, skipping");
        return;
    };
    p.load(MediaSource::Path(clip), vec![]).await.unwrap();
    let ev = wait_for(&mut p, 10, |e| matches!(e, PlayerEvent::FileLoaded { .. })).await;
    let PlayerEvent::FileLoaded { duration_ms: Some(d), .. } = ev else { panic!("{ev:?}") };
    assert!((2_500..=3_100).contains(&d), "{d}");
}

#[tokio::test]
async fn mpv_load_play_reports_time() {
    let Some(mut p) = launch().await else { return };
    load(&mut p).await;
    p.play().await.unwrap();
    wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::TimePos(ms) if *ms >= 500)).await;
}

#[tokio::test]
async fn mpv_seek_reports_seeked() {
    let Some(mut p) = launch().await else { return };
    load(&mut p).await;
    p.seek(5000).await.unwrap();
    let ev = wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::Seeked { .. })).await;
    let PlayerEvent::Seeked { position_ms } = ev else { unreachable!() };
    assert!((4_900..=5_100).contains(&position_ms), "{position_ms}");
}

#[tokio::test]
async fn mpv_pause_event() {
    let Some(mut p) = launch().await else { return };
    load(&mut p).await;
    p.play().await.unwrap();
    wait_for(&mut p, 5, |e| *e == PlayerEvent::Pause(false)).await;
    wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::TimePos(ms) if *ms >= 300)).await;
    p.pause().await.unwrap();
    let mut before = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match p.next_event().await.expect("player alive") {
                PlayerEvent::Pause(true) => return,
                ev => before.push(ev),
            }
        }
    })
    .await
    .expect("paused");
    // Right before the pause, the position it stopped at: asked of mpv once paused, not
    // the report of some frame before.
    assert!(matches!(before.last(), Some(PlayerEvent::TimePos(_))), "{before:?}");
}

#[tokio::test]
async fn mpv_speed_event() {
    let Some(mut p) = launch().await else { return };
    load(&mut p).await;
    p.set_speed(1.5).await.unwrap();
    wait_for(&mut p, 5, |e| *e == PlayerEvent::Speed(1.5)).await;
}

#[tokio::test]
async fn mpv_eof_without_pause() {
    let Some(mut p) = launch().await else { return };
    load(&mut p).await;
    p.seek(9_500).await.unwrap();
    wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::Seeked { .. })).await;
    p.play().await.unwrap();
    // keep-open must not pause at the end (that would look like a user pause).
    let ev =
        wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::Eof | PlayerEvent::Pause(true))).await;
    assert_eq!(ev, PlayerEvent::Eof);
}

#[tokio::test]
async fn mpv_osd_ok() {
    let Some(mut p) = launch().await else { return };
    p.osd("hello", 1000).await.unwrap();
}

#[tokio::test]
async fn mpv_load_failure_reported() {
    let Some(mut p) = launch().await else { return };
    p.load(MediaSource::Path("/nonexistent/sppy-missing.mkv".into()), vec![]).await.unwrap();
    wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::LoadFailed { .. })).await;
}

/// Without yt-dlp mpv only says "unrecognized file format"; the reason is in its log.
#[tokio::test]
async fn mpv_says_when_ytdlp_is_missing() {
    if !mpv_available() {
        eprintln!("mpv not found, skipping");
        return;
    }
    let ytdlp = sppy_player::ytdl::YtDlpSetup {
        path: Some("/nonexistent/yt-dlp".into()),
        ..Default::default()
    };
    let cfg = MpvConfig { headless: true, ytdlp, ..MpvConfig::default() };
    let mut p = MpvLauncher::new(cfg).launch().await.expect("launch mpv");
    // yt-dlp is started before anything is fetched: no network needed.
    let link = "https://www.youtube.com/watch?v=sppytest000";
    p.load(MediaSource::Link(link.into()), vec![]).await.unwrap();
    let ev = wait_for(&mut p, 10, |e| matches!(e, PlayerEvent::LoadFailed { .. })).await;
    assert!(
        matches!(&ev, PlayerEvent::LoadFailed { message } if message.contains("yt-dlp is not installed")),
        "{ev:?}"
    );
}

#[tokio::test]
async fn mpv_quit_gives_exited() {
    let Some(mut p) = launch().await else { return };
    p.quit().await;
    let ev = wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::Exited { .. })).await;
    assert_eq!(ev, PlayerEvent::Exited { code: Some(0) });
    let rest = tokio::time::timeout(Duration::from_secs(5), p.next_event()).await.unwrap();
    assert_eq!(rest, None);
}

#[cfg(unix)]
#[tokio::test]
async fn mpv_opens_non_utf8_path() {
    use std::os::unix::ffi::OsStrExt;
    let Some(mut p) = launch().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make_clip(dir.path(), 2) else { return };
    let odd = dir.path().join(std::ffi::OsStr::from_bytes(b"film-\xff.mkv"));
    std::fs::rename(&clip, &odd).unwrap();
    p.load(MediaSource::Path(odd), vec![]).await.unwrap();
    let ev = wait_for(&mut p, 10, |e| {
        matches!(e, PlayerEvent::FileLoaded { .. } | PlayerEvent::LoadFailed { .. })
    })
    .await;
    assert!(matches!(ev, PlayerEvent::FileLoaded { duration_ms: Some(_), .. }), "{ev:?}");
}

#[tokio::test]
async fn mpv_shows_the_first_external_subtitle() {
    let Some(mut p) = launch().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make_clip(dir.path(), 3) else { return };
    let srt = dir.path().join("a.srt");
    std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:03,000\nhello\n").unwrap();
    let other = dir.path().join("b.srt");
    std::fs::write(&other, "1\n00:00:00,000 --> 00:00:03,000\nother\n").unwrap();
    p.load(MediaSource::Path(clip), vec![MediaSource::Path(srt.clone()), MediaSource::Path(other)])
        .await
        .unwrap();
    wait_for(&mut p, 10, |e| matches!(e, PlayerEvent::FileLoaded { .. })).await;
    let path = p.get_property("current-tracks/sub/external-filename").await.unwrap();
    assert_eq!(path.as_str(), Some(srt.to_str().unwrap()));
    let count = p.get_property("track-list/count").await.unwrap();
    assert!(count.as_u64().unwrap() >= 3, "video + two subtitles: {count}");
}

#[cfg(unix)]
#[tokio::test]
async fn dropping_the_player_removes_its_socket() {
    let Some(p) = launch().await else { return };
    let sppy_player::mpv::ipc::IpcPath::Socket(path) = p.ipc_path().clone();
    assert!(path.exists());
    drop(p);
    assert!(!path.exists(), "{} left behind", path.display());
}

/// A seek still under way when another file is loaded ends with the old file: the new
/// file's start is not reported as a seek (it would reach the room as someone's jump).
#[tokio::test]
async fn a_seek_cut_short_by_a_load_is_no_seek_in_the_new_file() {
    let Some(mut p) = launch().await else { return };
    load(&mut p).await;
    p.seek(5000).await.unwrap();
    p.load(MediaSource::Url(MEDIA.into()), vec![]).await.unwrap();
    wait_for(&mut p, 10, |e| matches!(e, PlayerEvent::FileLoaded { .. })).await;
    let after = tokio::time::timeout(Duration::from_millis(1500), async {
        loop {
            match p.next_event().await {
                Some(PlayerEvent::Seeked { position_ms }) => return position_ms,
                Some(_) => {}
                None => std::future::pending().await,
            }
        }
    })
    .await;
    assert!(after.is_err(), "reported a seek to {:?} ms in the new file", after.ok());
}

/// The server's own files open without yt-dlp: one the server cannot give fails in mpv's
/// words, not behind an error of yt-dlp's generic extractor.
#[tokio::test]
async fn mpv_opens_a_server_url_without_ytdlp() {
    let Some(mut p) = launch().await else { return };
    // Nothing listens on the discard port: the open fails at once.
    let url = "http://127.0.0.1:9/media/0123456789abcdef?t=x";
    p.load(MediaSource::Url(url.into()), vec![]).await.unwrap();
    let ev = wait_for(&mut p, 10, |e| matches!(e, PlayerEvent::LoadFailed { .. })).await;
    assert!(
        matches!(&ev, PlayerEvent::LoadFailed { message } if message == "mpv could not open the media"),
        "{ev:?}"
    );
}

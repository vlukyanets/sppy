use std::time::Duration;

use sppy_player::mpv::{MpvConfig, MpvLauncher, MpvPlayer};
use sppy_player::{MediaSource, Player, PlayerCmd, PlayerEvent, PlayerLauncher};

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

fn load_cmd(media: MediaSource, subtitles: Vec<MediaSource>) -> PlayerCmd {
    PlayerCmd::Load { media, subtitles }
}

async fn load(p: &mut MpvPlayer) -> PlayerEvent {
    p.run(load_cmd(MediaSource::Url(MEDIA.into()), vec![])).await.unwrap();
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
async fn mpv_carries_out_seek_speed_and_osd() {
    let Some(mut p) = launch().await else { return };
    load(&mut p).await;
    p.run(PlayerCmd::Seek(5000)).await.unwrap();
    let ev = wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::Seeked { .. })).await;
    let PlayerEvent::Seeked { position_ms } = ev else { unreachable!() };
    assert!((4_900..=5_100).contains(&position_ms), "{position_ms}");
    p.run(PlayerCmd::SetSpeed(1.5)).await.unwrap();
    wait_for(&mut p, 5, |e| *e == PlayerEvent::Speed(1.5)).await;
    p.run(PlayerCmd::Osd { text: "hello".into(), duration_ms: 1000 }).await.unwrap();
}

#[tokio::test]
async fn mpv_pause_event() {
    let Some(mut p) = launch().await else { return };
    load(&mut p).await;
    p.run(PlayerCmd::Play).await.unwrap();
    wait_for(&mut p, 5, |e| *e == PlayerEvent::Pause(false)).await;
    wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::TimePos(ms) if *ms >= 300)).await;
    p.run(PlayerCmd::Pause).await.unwrap();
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
async fn mpv_eof_without_pause() {
    let Some(mut p) = launch().await else { return };
    load(&mut p).await;
    p.run(PlayerCmd::Seek(9_500)).await.unwrap();
    wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::Seeked { .. })).await;
    p.run(PlayerCmd::Play).await.unwrap();
    // keep-open must not pause at the end (that would look like a user pause).
    let ev =
        wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::Eof | PlayerEvent::Pause(true))).await;
    assert_eq!(ev, PlayerEvent::Eof);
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
    p.run(load_cmd(MediaSource::Link(link.into()), vec![])).await.unwrap();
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
    p.run(load_cmd(MediaSource::Path(odd), vec![])).await.unwrap();
    let ev = wait_for(&mut p, 10, |e| {
        matches!(e, PlayerEvent::FileLoaded { .. } | PlayerEvent::LoadFailed { .. })
    })
    .await;
    assert!(matches!(ev, PlayerEvent::FileLoaded { duration_ms: Some(_), .. }), "{ev:?}");
}

#[tokio::test]
async fn mpv_opens_a_file_with_its_duration_and_first_subtitle() {
    let Some(mut p) = launch().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make_clip(dir.path(), 3) else { return };
    let srt = dir.path().join("a.srt");
    std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:03,000\nhello\n").unwrap();
    let other = dir.path().join("b.srt");
    std::fs::write(&other, "1\n00:00:00,000 --> 00:00:03,000\nother\n").unwrap();
    p.run(load_cmd(
        MediaSource::Path(clip),
        vec![MediaSource::Path(srt.clone()), MediaSource::Path(other)],
    ))
    .await
    .unwrap();
    let ev = wait_for(&mut p, 10, |e| matches!(e, PlayerEvent::FileLoaded { .. })).await;
    let PlayerEvent::FileLoaded { duration_ms: Some(d), .. } = ev else { panic!("{ev:?}") };
    assert!((2_500..=3_100).contains(&d), "{d}");
    subtitles_added(&p, 2).await;
    assert_eq!(Some(&subtitles_shown(&p).await[..]), srt.to_str());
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
    p.run(PlayerCmd::Seek(5000)).await.unwrap();
    p.run(load_cmd(MediaSource::Url(MEDIA.into()), vec![])).await.unwrap();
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
    p.run(load_cmd(MediaSource::Url(url.into()), vec![])).await.unwrap();
    let ev = wait_for(&mut p, 10, |e| matches!(e, PlayerEvent::LoadFailed { .. })).await;
    assert!(
        matches!(&ev, PlayerEvent::LoadFailed { message } if message == "mpv could not open the media"),
        "{ev:?}"
    );
}

/// An HTTP server that answers nothing by itself: the test gets each request's connection.
async fn requests() -> (u16, tokio::net::TcpListener) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    (listener.local_addr().unwrap().port(), listener)
}

async fn answer(mut request: tokio::net::TcpStream, status: &str, body: &str) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _ = request.read(&mut [0u8; 4096]).await;
    let head =
        format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    let _ = request.write_all((head + body).as_bytes()).await;
    let _ = request.shutdown().await;
}

/// What the player says of opening items, up to the item with this title.
async fn openings_until(p: &mut MpvPlayer, title: &str) -> Vec<PlayerEvent> {
    let mut seen = Vec::new();
    loop {
        let opening = |e: &PlayerEvent| {
            matches!(e, PlayerEvent::FileLoaded { .. } | PlayerEvent::LoadFailed { .. })
        };
        let ev = wait_for(p, 10, opening).await;
        let last = matches!(&ev, PlayerEvent::FileLoaded { title: Some(t), .. } if t == title);
        seen.push(ev);
        if last {
            return seen;
        }
    }
}

/// An item that failed just before the next one was opened: its failure waits for a reason
/// in mpv's log, and must not be told as the next one's.
#[tokio::test]
async fn a_late_failure_is_not_the_next_items() {
    let Some(mut p) = launch().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make_clip(dir.path(), 3) else { return };
    let (port, server) = requests().await;
    let url = format!("http://127.0.0.1:{port}/gone.mkv");
    p.run(load_cmd(MediaSource::Url(url), vec![])).await.unwrap();
    let (request, _) = server.accept().await.unwrap();
    drop(server);
    answer(request, "404 Not Found", "").await;
    while p.get_property("idle-active").await.unwrap() != true {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    p.run(load_cmd(MediaSource::Path(clip), vec![])).await.unwrap();
    let seen = openings_until(&mut p, "clip.mkv").await;
    assert_eq!(seen.len(), 1, "{seen:?}");
}

/// The next item is opened while the subtitles of the one before are still being fetched:
/// that one is not told as open any more, and its other subtitles do not go to the next.
#[tokio::test]
async fn slow_subtitles_do_not_reach_the_next_item() {
    let Some(mut p) = launch().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make_clip(dir.path(), 3) else { return };
    let next = dir.path().join("next.mkv");
    std::fs::copy(&clip, &next).unwrap();
    let own = dir.path().join("own.srt");
    let srt = "1\n00:00:00,000 --> 00:00:03,000\nhello\n";
    std::fs::write(&own, srt).unwrap();
    let (port, server) = requests().await;
    let slow =
        (0..3).map(|i| MediaSource::Url(format!("http://127.0.0.1:{port}/{i}.srt"))).collect();
    p.run(load_cmd(MediaSource::Path(clip), slow)).await.unwrap();
    let (first, _) = server.accept().await.unwrap();
    // The load is under way before the first subtitle is there.
    let subtitles = vec![MediaSource::Path(own.clone())];
    let (loaded, ()) = tokio::join!(
        p.run(load_cmd(MediaSource::Path(next), subtitles)),
        answer(first, "200 OK", srt)
    );
    loaded.unwrap();
    tokio::spawn(async move {
        while let Ok((request, _)) = server.accept().await {
            answer(request, "200 OK", srt).await;
        }
    });
    let seen = openings_until(&mut p, "next.mkv").await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    subtitles_added(&p, 1).await;
    assert_eq!(Some(&subtitles_shown(&p).await[..]), own.to_str());
}

/// A link may turn out to be a list of videos. mpv would go on to the next one by itself,
/// while the room is still at this one, or has ended it.
#[tokio::test]
async fn a_list_behind_a_link_does_not_go_on_by_itself() {
    let Some(mut p) = launch().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make_clip(dir.path(), 2) else { return };
    std::fs::copy(&clip, dir.path().join("second.mkv")).unwrap();
    let list = dir.path().join("list.m3u");
    std::fs::write(&list, "#EXTM3U\nclip.mkv\nsecond.mkv\n").unwrap();
    p.run(load_cmd(MediaSource::Path(list), vec![])).await.unwrap();
    wait_for(&mut p, 10, |e| matches!(e, PlayerEvent::FileLoaded { .. })).await;
    p.run(PlayerCmd::Play).await.unwrap();
    let after = |e: &PlayerEvent| matches!(e, PlayerEvent::Eof | PlayerEvent::FileLoaded { .. });
    assert_eq!(wait_for(&mut p, 10, after).await, PlayerEvent::Eof);
    assert_eq!(p.get_property("filename").await.unwrap(), "clip.mkv");
}

/// mpv closes at once over an argument it does not know. It says which one.
#[tokio::test]
async fn an_argument_mpv_does_not_know_is_named_at_once() {
    if !mpv_available() {
        eprintln!("mpv not found, skipping");
        return;
    }
    let extra_args = vec!["--volum=70".into()];
    let cfg = MpvConfig { headless: true, extra_args, ..MpvConfig::default() };
    let launcher = MpvLauncher::new(cfg);
    let launched = tokio::time::timeout(Duration::from_secs(8), launcher.launch()).await;
    let launched = launched.expect("at once");
    let error = launched.err().expect("it cannot start").to_string();
    assert!(error.contains("volum") && error.contains("Extra arguments"), "{error}");
}

/// The room is told that the item cannot be opened: another video must not open instead.
#[tokio::test]
async fn a_list_whose_first_video_fails_does_not_go_on_to_the_second() {
    let Some(mut p) = launch().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make_clip(dir.path(), 2) else { return };
    let list = dir.path().join("list.m3u");
    std::fs::write(&list, "#EXTM3U\nmissing.mkv\nclip.mkv\n").unwrap();
    p.run(load_cmd(MediaSource::Path(list), vec![])).await.unwrap();
    let opened = |e: &PlayerEvent| {
        matches!(e, PlayerEvent::LoadFailed { .. } | PlayerEvent::FileLoaded { .. })
    };
    let first = wait_for(&mut p, 10, opened).await;
    assert!(matches!(first, PlayerEvent::LoadFailed { .. }), "{first:?}");
    let next = tokio::time::timeout(Duration::from_secs(2), async {
        while !opened(&p.next_event().await.expect("player alive")) {}
    });
    assert!(next.await.is_err(), "the second video was opened");
    assert_eq!(p.get_property("idle-active").await.unwrap(), true);
    // The next item of the room opens as ever.
    p.run(load_cmd(MediaSource::Path(clip), vec![])).await.unwrap();
    let next = wait_for(&mut p, 10, opened).await;
    assert!(matches!(next, PlayerEvent::FileLoaded { .. }), "{next:?}");
}

/// A proxy set for the whole system is for the internet: what the relay serves on this
/// computer it cannot reach, and it would learn the relay's key.
#[cfg(unix)]
#[tokio::test]
async fn mpv_does_not_ask_a_proxy_for_what_is_on_this_computer() {
    if !mpv_available() {
        eprintln!("mpv not found, skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ((proxy_port, proxy), (port, relay)) = (requests().await, requests().await);
    let mpv = dir.path().join("mpv");
    let script =
        format!("#!/bin/sh\nexport http_proxy=http://127.0.0.1:{proxy_port}\nexec mpv \"$@\"\n");
    write_program(&mpv, &script);
    let cfg = MpvConfig { headless: true, path: mpv, ..MpvConfig::default() };
    let mut p = MpvLauncher::new(cfg).launch().await.expect("launch mpv");
    p.run(load_cmd(MediaSource::Url(format!("http://127.0.0.1:{port}/a.mkv")), vec![]))
        .await
        .unwrap();
    let asked = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            _ = proxy.accept() => "the proxy",
            _ = relay.accept() => "the relay",
        }
    });
    assert_eq!(asked.await.expect("nobody was asked"), "the relay");
}

/// Another process writes it: a program some other test starts at that moment would get our
/// open file with it, and a file open for writing cannot be run ("Text file busy").
#[cfg(unix)]
fn write_program(path: &std::path::Path, script: &str) {
    let write = r#"printf %s "$1" >"$2" && chmod +x "$2""#;
    let mut sh = std::process::Command::new("sh");
    let written = sh.args(["-c", write, "sh", script]).arg(path).status().unwrap();
    assert!(written.success());
}

/// Launches an "mpv" that only tells where to listen: the test plays the rest of it. Gives
/// the launch under way, the socket's path and its listener.
#[cfg(unix)]
async fn launch_played(
    dir: &std::path::Path,
) -> (
    tokio::task::JoinHandle<sppy_player::PlayerResult<MpvPlayer>>,
    std::path::PathBuf,
    tokio::net::UnixListener,
) {
    let (mpv, told) = (dir.join("mpv"), dir.join("told"));
    let script = format!(
        "#!/bin/sh\nfor a; do case $a in --input-ipc-server=*) printf %s \"${{a#*=}}\" \
         >'{0}.new'; mv '{0}.new' '{0}';; esac; done\nexec sleep 60\n",
        told.display()
    );
    write_program(&mpv, &script);
    let cfg = MpvConfig { headless: true, path: mpv, ..MpvConfig::default() };
    let mut launched = tokio::spawn(async move { MpvLauncher::new(cfg).launch().await });
    let socket = async {
        loop {
            match std::fs::read_to_string(&told) {
                Ok(path) => break std::path::PathBuf::from(path),
                Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    };
    let socket = tokio::select! {
        socket = tokio::time::timeout(Duration::from_secs(10), socket) => socket.expect("no launch"),
        ended = &mut launched => panic!("no launch: {:?}", ended.unwrap().err()),
    };
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    (launched, socket, listener)
}

/// The player is tried again and again: each time a file would stay until sppy is closed.
#[cfg(unix)]
#[tokio::test]
async fn an_mpv_that_hangs_up_at_once_leaves_no_socket() {
    let dir = tempfile::tempdir().unwrap();
    let (launched, socket, listener) = launch_played(dir.path()).await;
    let hung_up = async { drop(listener.accept().await.unwrap()) };
    tokio::time::timeout(Duration::from_secs(10), hung_up).await.expect("nobody came");
    assert!(launched.await.unwrap().is_err(), "it hung up");
    let left = socket.exists();
    let _ = std::fs::remove_file(&socket);
    assert!(!left, "{} is left", socket.display());
}

/// Plays mpv's part with items and their subtitles. The first subtitle is on its way until
/// `land`, which is answered: it ends up with whatever item is open then, as with the real one.
#[cfg(unix)]
async fn play_mpv(
    connection: tokio::net::UnixStream,
    mut land: tokio::sync::oneshot::Receiver<tokio::sync::oneshot::Sender<()>>,
    tracks: std::sync::Arc<std::sync::Mutex<Vec<(u64, String)>>>,
    asked: tokio::sync::oneshot::Sender<()>,
) {
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (read, mut write) = connection.into_split();
    let mut lines = BufReader::new(read).lines();
    let (mut entry, mut id) = (0, 0);
    let (mut asked, mut on_its_way) = (Some(asked), None);
    loop {
        let line = tokio::select! {
            line = lines.next_line() => line,
            landed = &mut land, if on_its_way.is_some() => {
                let (file, request): (String, Value) = on_its_way.take().unwrap();
                id += 1;
                tracks.lock().unwrap().push((id, file));
                landed.unwrap().send(()).unwrap();
                let reply = json!({ "request_id": request, "error": "success" });
                write.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                continue;
            }
        };
        let Ok(Some(line)) = line else { return };
        let message: Value = serde_json::from_str(&line).unwrap();
        let (command, request) = (&message["command"], &message["request_id"]);
        let mut events = vec![];
        let data = match (command[0].as_str().unwrap(), command[1].as_str()) {
            ("loadfile", _) => {
                entry += 1;
                tracks.lock().unwrap().clear();
                events.push(json!({ "event": "start-file", "playlist_entry_id": entry }));
                events.push(json!({ "event": "file-loaded" }));
                json!({ "playlist_entry_id": entry })
            }
            ("get_property", Some("track-list")) => {
                let track = |(id, file): &(u64, String)| json!({ "type": "sub", "id": id, "external-filename": file });
                tracks.lock().unwrap().iter().map(track).collect()
            }
            ("sub-add", Some(file)) if command[2] == "auto" => {
                if let Some(asked) = asked.take() {
                    on_its_way = Some((file.to_owned(), request.clone()));
                    asked.send(()).unwrap();
                    continue;
                }
                id += 1;
                tracks.lock().unwrap().push((id, file.to_owned()));
                Value::Null
            }
            ("sub-remove", _) => {
                tracks.lock().unwrap().retain(|(id, _)| command[1] != *id);
                Value::Null
            }
            _ => Value::Null,
        };
        let reply = json!({ "request_id": request, "error": "success", "data": data });
        for line in std::iter::once(reply).chain(events) {
            write.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        }
    }
}

/// mpv may be done with a subtitle of the item before only when the next one is open and its
/// tracks have been looked at. That one may have the same subtitle, if it is the same item.
#[cfg(unix)]
#[tokio::test]
async fn a_subtitle_that_comes_after_the_next_item_is_open_does_not_stay() {
    let url = |name: &str| format!("http://127.0.0.1:1/{name}.srt");
    for next in [vec![], vec![url("own")], vec![url("slow"), url("own")]] {
        let dir = tempfile::tempdir().unwrap();
        let (launched, _, listener) = launch_played(dir.path()).await;
        let (connection, _) = listener.accept().await.unwrap();
        let (land, landing) = tokio::sync::oneshot::channel();
        let (asking, asked) = tokio::sync::oneshot::channel();
        let tracks = std::sync::Arc::<std::sync::Mutex<Vec<(u64, String)>>>::default();
        tokio::spawn(play_mpv(connection, landing, tracks.clone(), asking));
        let mut p = launched.await.unwrap().unwrap();
        let item = |subtitles: &[String]| {
            let subtitles = subtitles.iter().cloned().map(MediaSource::Url).collect();
            load_cmd(MediaSource::Url(MEDIA.into()), subtitles)
        };
        let opened = |e: &PlayerEvent| matches!(e, PlayerEvent::FileLoaded { .. });
        p.run(item(&[url("slow")])).await.unwrap();
        wait_for(&mut p, 5, opened).await;
        asked.await.unwrap();
        p.run(item(&next)).await.unwrap();
        wait_for(&mut p, 5, opened).await;
        // A round trip or two: what is done as soon as the item is open has been done.
        for _ in 0..3 {
            p.get_property("track-list").await.unwrap();
        }
        let (landed, has_landed) = tokio::sync::oneshot::channel();
        land.send(landed).unwrap();
        has_landed.await.unwrap();
        let there =
            || -> Vec<_> { tracks.lock().unwrap().iter().map(|(_, file)| file.clone()).collect() };
        let right = async {
            while there() != next {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let right = tokio::time::timeout(Duration::from_secs(3), right).await;
        assert!(right.is_ok(), "{:?} instead of {next:?}", there());
    }
}

/// The subtitles of an item wait for what mpv still does for the one before: that ends with
/// its item, also when the server never answers.
#[tokio::test]
async fn a_subtitle_that_never_comes_does_not_hold_up_those_of_the_next_item() {
    let Some(mut p) = launch().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make_clip(dir.path(), 3) else { return };
    let own = dir.path().join("own.srt");
    std::fs::write(&own, "1\n00:00:00,000 --> 00:00:03,000\nhello\n").unwrap();
    let (port, server) = requests().await;
    let never = vec![MediaSource::Url(format!("http://127.0.0.1:{port}/0.srt"))];
    p.run(load_cmd(MediaSource::Path(clip.clone()), never)).await.unwrap();
    let _unanswered = server.accept().await.unwrap();
    let subtitles = vec![MediaSource::Path(own.clone())];
    p.run(load_cmd(MediaSource::Path(clip), subtitles)).await.unwrap();
    subtitles_added(&p, 1).await;
    assert_eq!(Some(&subtitles_shown(&p).await[..]), own.to_str());
}

/// Subtitles come from the server, one after another. The room does not wait for them, nor
/// does mpv leave a command undone meanwhile.
#[tokio::test]
async fn an_item_is_open_and_plays_before_its_subtitles_are_there() {
    let Some(mut p) = launch().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = make_clip(dir.path(), 30) else { return };
    let (port, server) = requests().await;
    let urls: Vec<_> = (0..2).map(|i| format!("http://127.0.0.1:{port}/{i}.srt")).collect();
    let subtitles = urls.iter().cloned().map(MediaSource::Url).collect();
    p.run(load_cmd(MediaSource::Path(clip), subtitles)).await.unwrap();
    let (first, _) = server.accept().await.unwrap();
    wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::FileLoaded { .. })).await;
    let played = tokio::time::timeout(Duration::from_secs(5), p.run(PlayerCmd::Play)).await;
    played.expect("mpv does nothing until it has the subtitle").unwrap();
    wait_for(&mut p, 5, |e| matches!(e, PlayerEvent::TimePos(ms) if *ms > 0)).await;
    let srt = "1\n00:00:00,000 --> 00:00:03,000\nhello\n";
    answer(first, "200 OK", srt).await;
    let (second, _) = server.accept().await.unwrap();
    answer(second, "200 OK", srt).await;
    subtitles_added(&p, 2).await;
    assert_eq!(subtitles_shown(&p).await, urls[0], "the first one is shown");
}

/// Waits until the item has this many subtitle tracks besides its video.
async fn subtitles_added(p: &MpvPlayer, count: u64) {
    let added = async {
        while p.get_property("track-list/count").await.unwrap() != count + 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(10), added).await.is_err() {
        panic!("subtitles added: {:?}", p.get_property("track-list").await);
    }
}

/// The file of the subtitles shown, once there are any: they are chosen after they are added.
async fn subtitles_shown(p: &MpvPlayer) -> String {
    let shown = async {
        loop {
            match p.get_property("current-tracks/sub/external-filename").await {
                Ok(name) => return name.as_str().expect("a file name").to_owned(),
                Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), shown).await.expect("subtitles shown")
}

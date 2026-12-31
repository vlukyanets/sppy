mod common;

use std::path::Path;

use common::*;
use sppy_proto::*;
use sppy_server::{MediaRoot, ServerConfig, ServerHandle};

fn content() -> Vec<u8> {
    (0..1000u32).map(|i| (i % 256) as u8).collect()
}

/// Server with one media folder: `Movie.mkv` (+ `Movie.en.srt`).
async fn media_server(dir: &Path) -> (ServerHandle, tempfile::TempDir) {
    let media = tempfile::tempdir().unwrap();
    std::fs::write(media.path().join("Movie.mkv"), content()).unwrap();
    std::fs::write(media.path().join("Movie.en.srt"), b"1\n00:00:01,000 --> 00:00:02,000\nhi\n")
        .unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    (start_server(dir, cfg).await, media)
}

fn movie_id(server: &ServerHandle, media: &tempfile::TempDir) -> FileId {
    server.file_id(media.path(), Path::new("Movie.mkv"))
}

#[tokio::test]
async fn a_file_is_served_whole_or_in_part_to_a_valid_token() {
    let dir = tempfile::tempdir().unwrap();
    let (server, media) = media_server(dir.path()).await;
    let (_c, w) =
        TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "g")
            .await;
    let base = format!("https://{}/media/{}", server.local_addr, movie_id(&server, &media).0);
    let http = https();
    assert_eq!(http.get(&base).send().await.unwrap().status(), 401);
    assert_eq!(http.get(&base).bearer_auth("wrong").send().await.unwrap().status(), 401);
    // Never in the URL: URLs end up in players' titles, histories and proxies' logs.
    let in_url = http.get(format!("{base}?t={}", w.session_token)).send().await.unwrap();
    assert_eq!(in_url.status(), 401);
    let ok = http.get(&base).bearer_auth(&w.session_token).send().await.unwrap();
    assert_eq!(ok.status(), 200);
    assert_eq!(ok.bytes().await.unwrap().to_vec(), content());
    let part = http.get(&base).header("Range", "bytes=10-19").bearer_auth(&w.session_token);
    let part = part.send().await.unwrap();
    assert_eq!(part.status(), 206);
    assert_eq!(part.headers()["content-range"], "bytes 10-19/1000");
    assert_eq!(part.bytes().await.unwrap().to_vec(), content()[10..20].to_vec());
    server.shutdown().await;
}

#[tokio::test]
async fn token_invalid_after_leave() {
    let dir = tempfile::tempdir().unwrap();
    let (server, media) = media_server(dir.path()).await;
    let (mut c, w) =
        TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "g")
            .await;
    c.send(ClientMsg::Bye).await;
    let url = format!("https://{}/media/{}", server.local_addr, movie_id(&server, &media).0);
    let mut status = 0;
    for _ in 0..20 {
        status =
            https().get(&url).bearer_auth(&w.session_token).send().await.unwrap().status().as_u16();
        if status == 401 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(status, 401);
    server.shutdown().await;
}

#[tokio::test]
async fn the_join_brings_the_library_tree_and_items_get_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let (server, media) = media_server(dir.path()).await;
    let (mut h, _) =
        TestClient::join(server.local_addr, Auth::Host { token: server.host_token.clone() }, "h")
            .await;
    let roots = h.library_until(|_| true).await;
    let LibraryNode::Dir { name, children } = &roots[0] else { panic!() };
    assert_eq!(name, "Movies");
    assert!(
        matches!(&children[0], LibraryNode::File { name, subtitles, .. } if name == "Movie.mkv" && subtitles.len() == 1)
    );
    h.send(ClientMsg::command(
        1,
        Action::PlaylistAdd {
            sources: vec![Source::File { file_id: movie_id(&server, &media) }],
            after: None,
        },
    ))
    .await;
    // The fingerprint is hashed in the background: it comes with the add or shortly after.
    let ServerMsg::Playlist { items } = h
        .recv_until(|m| matches!(m, ServerMsg::Playlist { items } if items.first().is_some_and(|i| i.fingerprint.is_some())))
        .await
    else {
        unreachable!()
    };
    assert_eq!(items[0].fingerprint.as_ref().unwrap().size, 1000);
    assert_eq!(items[0].title, "Movie");
    assert_eq!(items[0].subtitles.len(), 1);
    server.shutdown().await;
}

/// It tells what everyone may watch, no more than that, and only to who is in a room.
#[tokio::test]
async fn the_library_is_for_participants_only() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _media) = media_server(dir.path()).await;
    let auth = Auth::Invite { token: server.invite_token() };
    let (mut c, _) = TestClient::join(server.local_addr, auth, "g").await;
    let told = c.recv_until(|m| matches!(m, ServerMsg::Library { .. })).await;
    let ServerMsg::Library { version } = told else { unreachable!() };
    let list = c.fetch_library().await;
    // The scan that hashes the files may have ended in between.
    if list.version != version {
        c.recv_until(|m| *m == ServerMsg::Library { version: list.version.clone() }).await;
    }
    let url = format!("https://{}/library", server.local_addr);
    assert_eq!(https().get(&url).send().await.unwrap().status(), 401);
    assert_eq!(https().get(&url).bearer_auth("wrong").send().await.unwrap().status(), 401);
    server.shutdown().await;
}

#[tokio::test]
async fn rescan_by_host_finds_new_files_guest_denied() {
    let dir = tempfile::tempdir().unwrap();
    let (server, media) = media_server(dir.path()).await;
    let (mut h, _) =
        TestClient::join(server.local_addr, Auth::Host { token: server.host_token.clone() }, "h")
            .await;
    let (mut g, _) =
        TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "g")
            .await;
    g.send(ClientMsg::command(9, Action::RescanLibrary)).await;
    let m = g.recv_until(|m| matches!(m, ServerMsg::Denied { .. })).await;
    assert_eq!(m, ServerMsg::Denied { req_id: 9, code: ErrorCode::NotHost });
    std::fs::write(media.path().join("New.mp4"), b"new").unwrap();
    h.send(ClientMsg::command(1, Action::RescanLibrary)).await;
    let found = |roots: &[LibraryNode]| matches!(&roots[0], LibraryNode::Dir { children, .. } if children.len() == 2);
    g.library_until(found).await;
    server.shutdown().await;
}

#[tokio::test]
async fn shutdown_does_not_hang_on_an_open_stream() {
    let dir = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    std::fs::write(media.path().join("Big.mkv"), vec![0u8; 64 * 1024 * 1024]).unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    let server = start_server(dir.path(), cfg).await;
    let (_c, w) =
        TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "g")
            .await;
    let id = server.file_id(media.path(), Path::new("Big.mkv"));
    let url = format!("https://{}/media/{}", server.local_addr, id.0);
    // Like mpv: an open-ended range request whose body is not being read.
    let _stalled = https()
        .get(url)
        .header("Range", "bytes=0-")
        .bearer_auth(&w.session_token)
        .send()
        .await
        .unwrap();
    let addr = server.local_addr;
    let done = tokio::time::timeout(std::time::Duration::from_secs(6), server.shutdown()).await;
    assert!(done.is_ok(), "shutdown hung");
    // The app may start the next server at once.
    std::net::TcpListener::bind(addr).expect("the port is still taken");
}

#[tokio::test]
async fn subtitles_and_their_vobsub_data_are_served() {
    let dir = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    std::fs::write(media.path().join("Movie.mkv"), b"video").unwrap();
    std::fs::write(media.path().join("Movie.idx"), b"index file").unwrap();
    std::fs::write(media.path().join("Movie.sub"), b"subpicture data").unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    let server = start_server(dir.path(), cfg).await;
    let (mut c, w) =
        TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "g")
            .await;
    let roots = c.library_until(|_| true).await;
    let LibraryNode::Dir { children, .. } = &roots[0] else { panic!() };
    let LibraryNode::File { subtitles, .. } = &children[0] else { panic!() };
    assert_eq!(subtitles.len(), 1);
    let sub = |index| {
        format!("https://{}/media/{}/sub/{index}", server.local_addr, movie_id(&server, &media).0)
    };
    let missing = sub(subtitles[0].index ^ 1);
    let missing = https().get(missing).bearer_auth(&w.session_token).send().await.unwrap();
    assert_eq!(missing.status(), 404);
    let base = sub(subtitles[0].index);
    let idx = https().get(&base).bearer_auth(&w.session_token).send().await.unwrap();
    assert_eq!(idx.bytes().await.unwrap().as_ref(), b"index file");
    let data = https()
        .get(format!("{base}/companion"))
        .bearer_auth(&w.session_token)
        .send()
        .await
        .unwrap();
    assert_eq!(data.status(), 200);
    assert_eq!(data.bytes().await.unwrap().as_ref(), b"subpicture data");
    assert_eq!(https().get(format!("{base}/companion")).send().await.unwrap().status(), 401);
    server.shutdown().await;
}

/// Whoever is removed from the room stops getting the file they are downloading, not only
/// the next one.
#[tokio::test(flavor = "multi_thread")]
async fn a_kick_ends_a_download_under_way() {
    use futures_util::StreamExt;

    // Far more than the sockets' buffers hold; sparse, so it takes no disk.
    const SIZE: u64 = 256 << 20;
    let dir = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    std::fs::File::create(media.path().join("Movie.mkv")).unwrap().set_len(SIZE).unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    let server = start_server(dir.path(), cfg).await;
    let host = Auth::Host { token: server.host_token.clone() };
    let (mut host, _) = TestClient::join(server.local_addr, host, "h").await;
    let guest = Auth::Invite { token: server.invite_token() };
    let (_guest, w) = TestClient::join(server.local_addr, guest, "g").await;
    let url = format!("https://{}/media/{}", server.local_addr, movie_id(&server, &media).0);
    let res = https().get(&url).bearer_auth(&w.session_token).send().await.unwrap();
    let mut body = res.bytes_stream();
    let mut got = body.next().await.unwrap().unwrap().len() as u64;

    host.send(ClientMsg::command(1, Action::Kick { participant_id: w.participant_id })).await;
    host.recv_until(|m| {
        matches!(m, ServerMsg::Room(r) if r.participants.iter().all(|p| p.id != w.participant_id))
    })
    .await;

    while let Some(Ok(chunk)) = body.next().await {
        got += chunk.len() as u64;
    }
    assert!(got < SIZE, "all of the file came after the kick");
    server.shutdown().await;
}

/// How many times this process has `Stalled.mkv` open: the server runs in it.
#[cfg(target_os = "linux")]
fn stalled_films_open() -> usize {
    let open = std::fs::read_dir("/proc/self/fd").unwrap().flatten();
    open.filter(|e| std::fs::read_link(e.path()).is_ok_and(|p| p.ends_with("Stalled.mkv"))).count()
}

/// How far this process has read in that file.
#[cfg(target_os = "linux")]
fn stalled_film_read() -> Option<u64> {
    let mut open = std::fs::read_dir("/proc/self/fd").unwrap().flatten();
    let film =
        open.find(|e| std::fs::read_link(e.path()).is_ok_and(|p| p.ends_with("Stalled.mkv")))?;
    let info = Path::new("/proc/self/fdinfo").join(film.file_name());
    let info = std::fs::read_to_string(info).ok()?;
    info.lines().find_map(|l| l.strip_prefix("pos:")?.trim().parse().ok())
}

/// Whoever is kicked cannot keep the file and the connection by not reading what was sent.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_kick_ends_a_download_nobody_reads() {
    let dir = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    let film = std::fs::File::create(media.path().join("Stalled.mkv")).unwrap();
    film.set_len(200 << 20).unwrap();
    drop(film);
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    let server = start_server(dir.path(), cfg).await;
    let host = Auth::Host { token: server.host_token.clone() };
    let (mut host, _) = TestClient::join(server.local_addr, host, "h").await;
    let guest = Auth::Invite { token: server.invite_token() };
    let (_guest, w) = TestClient::join(server.local_addr, guest, "g").await;
    let id = server.file_id(media.path(), Path::new("Stalled.mkv"));
    let url = format!("https://{}/media/{}", server.local_addr, id.0);
    let _unread = https().get(&url).bearer_auth(&w.session_token).send().await.unwrap();
    // Until the server has nowhere left to write: it reads on in the film no more.
    let mut read = None;
    let stalled = async {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let now = stalled_film_read();
            if now > Some(0) && now == read {
                return;
            }
            read = now;
        }
    };
    let stalled = tokio::time::timeout(std::time::Duration::from_secs(10), stalled).await;
    assert!(stalled.is_ok(), "the film is read to its end, or not at all");

    host.send(ClientMsg::command(1, Action::Kick { participant_id: w.participant_id })).await;
    let closed = async {
        while stalled_films_open() > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    let closed = tokio::time::timeout(std::time::Duration::from_secs(5), closed).await;
    assert!(closed.is_ok(), "the film is still open");
    server.shutdown().await;
}

/// The files a process may have open are few: one participant cannot take them all, and
/// others still get theirs.
#[tokio::test]
async fn a_participant_has_only_so_many_downloads_at_once() {
    const SIZE: u64 = 64 << 20;
    let dir = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    std::fs::File::create(media.path().join("Movie.mkv")).unwrap().set_len(SIZE).unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    let server = start_server(dir.path(), cfg).await;
    let url = format!("https://{}/media/{}", server.local_addr, movie_id(&server, &media).0);
    let invite = || Auth::Invite { token: server.invite_token() };
    let (_a, a) = TestClient::join(server.local_addr, invite(), "a").await;
    let (_b, b) = TestClient::join(server.local_addr, invite(), "b").await;
    let get = async |token: &str| https().get(&url).bearer_auth(token).send().await.unwrap();
    let mut held = Vec::new();
    for _ in 0..sppy_server::MAX_DOWNLOADS {
        held.push(get(&a.session_token).await);
    }
    assert!(held.iter().all(|r| r.status() == 200));
    assert_eq!(get(&a.session_token).await.status(), 429);
    assert_eq!(get(&b.session_token).await.status(), 200, "someone else's");
    held.pop();
    let again = async {
        while get(&a.session_token).await.status() != 200 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    let again = tokio::time::timeout(std::time::Duration::from_secs(5), again).await;
    assert!(again.is_ok(), "one that ended makes room for the next");
    server.shutdown().await;
}

/// A session token changes with each comeback; a download begun with the one before goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_comeback_does_not_end_a_download_under_way() {
    use futures_util::StreamExt;

    const SIZE: u64 = 64 << 20;
    let dir = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    std::fs::File::create(media.path().join("Movie.mkv")).unwrap().set_len(SIZE).unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        ..test_config()
    };
    let server = start_server(dir.path(), cfg).await;
    let guest = Auth::Invite { token: server.invite_token() };
    let (old, w) = TestClient::join(server.local_addr, guest, "g").await;
    let url = format!("https://{}/media/{}", server.local_addr, movie_id(&server, &media).0);
    let res = https().get(&url).bearer_auth(&w.session_token).send().await.unwrap();
    let mut body = res.bytes_stream();
    let mut got = body.next().await.unwrap().unwrap().len() as u64;

    drop(old);
    let back = Auth::Resume { session_token: w.session_token.clone() };
    let (mut new, _) = TestClient::join(server.local_addr, back, "g").await;
    // Speaking with the new token ends the old one.
    new.send(ClientMsg::ping(0)).await;
    new.recv_until(|m| matches!(m, ServerMsg::Pong { .. })).await;
    let refused = https().get(&url).bearer_auth(&w.session_token).send().await.unwrap();
    assert_eq!(refused.status(), 401);

    while let Some(Ok(chunk)) = body.next().await {
        got += chunk.len() as u64;
    }
    assert_eq!(got, SIZE);
    server.shutdown().await;
}

/// What stands in a file's place since the scan is not sent: a link out of the shared
/// folders leads to what nobody shared, and opening a pipe would wait for ever.
#[cfg(unix)]
#[tokio::test]
async fn what_took_a_files_place_since_the_scan_is_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let (server, media) = media_server(dir.path()).await;
    let (_c, w) =
        TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "g")
            .await;
    let url = format!("https://{}/media/{}", server.local_addr, movie_id(&server, &media).0);
    let status = async || {
        let request = https().get(&url).bearer_auth(&w.session_token).send();
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), request).await;
        answer.expect("an answer").unwrap().status()
    };
    assert_eq!(status().await, 200);

    let film = media.path().join("Movie.mkv");
    let private = dir.path().join("private");
    std::fs::write(&private, b"private").unwrap();
    std::fs::remove_file(&film).unwrap();
    std::os::unix::fs::symlink(&private, &film).unwrap();
    assert_eq!(status().await, 404, "a link out");

    std::fs::remove_file(&film).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&film).status().unwrap().success());
    assert_eq!(status().await, 404, "a pipe");
    server.shutdown().await;
}

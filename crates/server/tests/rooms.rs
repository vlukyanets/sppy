//! Several rooms on one server: each with its own links, people, playlist and state; the
//! library is shared, and only the main room's host (the admin link) changes its folders.

mod common;

use common::*;
use sppy_proto::*;
use sppy_server::{MediaRoot, ServerConfig, rooms};

fn invite(t: &sppy_server::tokens::Tokens) -> Auth {
    Auth::Invite { token: t.invite.clone() }
}

fn host(t: &sppy_server::tokens::Tokens) -> Auth {
    Auth::Host { token: t.host.clone() }
}

fn item_urls(playlist: &[Item]) -> Vec<String> {
    playlist
        .iter()
        .filter_map(|i| match &i.source {
            Source::Url { url } => Some(url.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn rooms_are_kept_apart() {
    let dir = tempfile::tempdir().unwrap();
    let movies = rooms::add(dir.path(), "movies").unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let main_invite = Auth::Invite { token: server.invite_token() };

    let (mut a, wa) = TestClient::join(server.local_addr, main_invite, "ann").await;
    let (mut b, wb) = TestClient::join(server.local_addr, invite(&movies), "ann").await;
    assert_eq!(wa.room.room_id, RoomId::main());
    assert_eq!(wb.room.room_id, RoomId("movies".into()), "the same nickname in another room");

    let req = b.req();
    b.send(ClientMsg::command(
        req,
        Action::PlaylistAdd {
            sources: vec![Source::Url { url: "https://example.org/v".into() }],
            after: None,
        },
    ))
    .await;
    b.recv_until(|m| matches!(m, ServerMsg::Playlist { items } if item_urls(items).len() == 1))
        .await;
    // Nothing of it reaches the main room.
    let quiet = std::time::Duration::from_millis(300);
    while let Ok(msg) = tokio::time::timeout(quiet, a.recv()).await {
        assert!(!matches!(&msg, ServerMsg::Playlist { items } if !items.is_empty()), "{msg:?}");
    }
    let (_c, wc) = TestClient::join(server.local_addr, invite(&movies), "cid").await;
    assert_eq!(item_urls(&wc.playlist), ["https://example.org/v"]);
    server.shutdown().await;

    // Each room keeps its playlist across a restart.
    let server = start_server(dir.path(), test_config()).await;
    let (_d, wd) = TestClient::join(server.local_addr, invite(&movies), "dan").await;
    assert_eq!(item_urls(&wd.playlist), ["https://example.org/v"]);
    let (_e, we) =
        TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "eve")
            .await;
    assert!(item_urls(&we.playlist).is_empty());
    server.shutdown().await;
}

#[tokio::test]
async fn a_room_added_while_the_server_runs_opens_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let late = rooms::add(dir.path(), "late").unwrap();
    let (_c, w) = TestClient::join(server.local_addr, invite(&late), "ann").await;
    assert_eq!(w.room.room_id, RoomId("late".into()));
    server.shutdown().await;
}

#[tokio::test]
async fn a_session_resumes_in_its_room() {
    let dir = tempfile::tempdir().unwrap();
    let movies = rooms::add(dir.path(), "movies").unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let (c, w) = TestClient::join(server.local_addr, invite(&movies), "ann").await;
    drop(c);
    let (_c, again) = TestClient::join(
        server.local_addr,
        Auth::Resume { session_token: w.session_token.clone() },
        "ann",
    )
    .await;
    assert_eq!(
        (again.room.room_id, again.participant_id),
        (RoomId("movies".into()), w.participant_id)
    );
    server.shutdown().await;
}

#[tokio::test]
async fn the_library_is_shared_but_only_the_admin_changes_folders() {
    let dir = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    std::fs::create_dir(media.path().join("extra")).unwrap();
    std::fs::write(media.path().join("Movie.mkv"), b"x").unwrap();
    let movies = rooms::add(dir.path(), "movies").unwrap();
    let cfg = ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.path().to_path_buf() }],
        media_root: Some(media.path().to_path_buf()),
        ..test_config()
    };
    let server = start_server(dir.path(), cfg).await;
    let (mut room_host, _) = TestClient::join(server.local_addr, host(&movies), "rh").await;
    let lib = room_host.recv_until(|m| matches!(m, ServerMsg::Library { .. })).await;
    assert!(matches!(lib, ServerMsg::Library { roots } if !roots.is_empty()), "shared library");

    let path = media.path().join("extra").to_string_lossy().into_owned();
    let req = room_host.req();
    room_host
        .send(ClientMsg::command(req, Action::AddMediaFolder { path: path.clone(), name: None }))
        .await;
    let denied = room_host.recv_until(|m| matches!(m, ServerMsg::Denied { .. })).await;
    assert!(
        matches!(denied, ServerMsg::Denied { code: ErrorCode::NotHost, .. }),
        "a room's host is not the server's admin: {denied:?}"
    );

    let admin = Auth::Host { token: server.host_token.clone() };
    let (mut admin, _) = TestClient::join(server.local_addr, admin, "admin").await;
    let req = admin.req();
    admin.send(ClientMsg::command(req, Action::AddMediaFolder { path, name: None })).await;
    admin
        .recv_until(|m| matches!(m, ServerMsg::MediaFolders { folders, .. } if folders.len() == 2))
        .await;
    server.shutdown().await;
}

#[test]
fn room_names_are_checked() {
    let dir = tempfile::tempdir().unwrap();
    for bad in ["", "main", "a b", "../up", "x".repeat(33).as_str(), "кино"] {
        assert!(rooms::add(dir.path(), bad).is_err(), "{bad:?}");
    }
    rooms::add(dir.path(), "Movies_2-b").unwrap();
    assert!(rooms::add(dir.path(), "Movies_2-b").is_err(), "already there");
    assert_eq!(rooms::list(dir.path()), ["Movies_2-b"]);
    rooms::remove(dir.path(), "Movies_2-b").unwrap();
    assert!(rooms::list(dir.path()).is_empty());
    assert!(rooms::remove(dir.path(), "Movies_2-b").is_err(), "no such room");
}

/// Join with `auth` until the server answers as `want` says (it looks at the files a
/// command line changed within a tick or so).
async fn eventually_joins(addr: std::net::SocketAddr, auth: Auth, nick: &str, want: bool) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let (_c, first) = TestClient::hello(addr, auth.clone(), nick).await;
        if matches!(first, ServerMsg::Welcome(_)) == want {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "{nick}: still {first:?}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// `sppy-server rotate-invite` / `rotate-host-token` on a running server: the new links
/// work and the old ones no longer let anyone in, without a restart. Those in the room
/// stay.
#[tokio::test]
async fn new_tokens_from_the_command_line_apply_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let addr = server.local_addr;
    let (old_invite, old_host) = (server.invite_token(), server.host_token.clone());
    let (mut inside, _) =
        TestClient::join(addr, Auth::Invite { token: old_invite.clone() }, "in").await;

    let new = sppy_server::tokens::rotate_invite(dir.path()).unwrap();
    eventually_joins(addr, Auth::Invite { token: new.invite.clone() }, "new", true).await;
    eventually_joins(addr, Auth::Invite { token: old_invite }, "old", false).await;
    assert_eq!(server.invite_token(), new.invite);

    let new = sppy_server::tokens::rotate_host(dir.path()).unwrap();
    eventually_joins(addr, Auth::Host { token: new.host.clone() }, "newhost", true).await;
    eventually_joins(addr, Auth::Host { token: old_host }, "oldhost", false).await;

    inside.send(ClientMsg::Chat { text: "still here".into() }).await;
    inside
        .recv_until(|m| matches!(m, ServerMsg::Event(Event::Chat(c)) if c.text == "still here"))
        .await;
    server.shutdown().await;
}

/// `sppy-server room remove` on a running server closes the room at once; added again,
/// it is a new, empty room.
#[tokio::test]
async fn a_room_removed_while_the_server_runs_closes_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let movies = rooms::add(dir.path(), "movies").unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let addr = server.local_addr;
    let (mut b, _) = TestClient::join(addr, invite(&movies), "bob").await;
    let req = b.req();
    b.send(ClientMsg::command(
        req,
        Action::PlaylistAdd {
            sources: vec![Source::Url { url: "https://example.org/v".into() }],
            after: None,
        },
    ))
    .await;
    b.recv_until(|m| matches!(m, ServerMsg::Playlist { items } if !items.is_empty())).await;

    rooms::remove(dir.path(), "movies").unwrap();
    b.recv_until_closed().await;
    eventually_joins(addr, invite(&movies), "ann", false).await;
    // The main room is untouched.
    TestClient::join(addr, Auth::Invite { token: server.invite_token() }, "eve").await;

    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert!(!rooms::room_dir(dir.path(), "movies").exists(), "nothing saved back into it");
    let again = rooms::add(dir.path(), "movies").unwrap();
    // New rooms are looked for at most once a second after a wrong token, as above.
    eventually_joins(addr, invite(&again), "probe", true).await;
    let (_c, w) = TestClient::join(addr, invite(&again), "cid").await;
    assert_eq!(w.room.room_id, RoomId("movies".into()));
    assert!(w.playlist.is_empty(), "a new room");
    server.shutdown().await;
}

/// Ann is in the room `movies`, with a link in its playlist.
async fn ann_in_movies(dir: &std::path::Path, addr: std::net::SocketAddr) -> TestClient {
    let movies = sppy_server::tokens::load(&rooms::room_dir(dir, "movies")).unwrap().unwrap();
    let (mut c, _) = TestClient::join(addr, invite(&movies), "ann").await;
    let sources = vec![Source::Url { url: "https://example.org/old".into() }];
    let req = c.req();
    c.send(ClientMsg::command(req, Action::PlaylistAdd { sources, after: None })).await;
    c.recv_until(|m| matches!(m, ServerMsg::Playlist { items } if !items.is_empty())).await;
    c
}

/// `room remove` and `room add` at once: the server never sees the room gone.
#[tokio::test]
async fn a_room_removed_and_added_again_at_once_is_a_new_one() {
    let dir = tempfile::tempdir().unwrap();
    rooms::add(dir.path(), "movies").unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let mut old = ann_in_movies(dir.path(), server.local_addr).await;

    rooms::remove(dir.path(), "movies").unwrap();
    rooms::add(dir.path(), "movies").unwrap();
    // Its links may be changed as well before the server looks.
    let again = sppy_server::tokens::rotate_invite(&rooms::room_dir(dir.path(), "movies")).unwrap();
    old.recv_until_closed().await;
    eventually_joins(server.local_addr, invite(&again), "probe", true).await;
    let (mut c, w) = TestClient::join(server.local_addr, invite(&again), "dan").await;
    assert!(w.playlist.is_empty(), "{:?}", w.playlist);
    assert!(w.room.participants.iter().all(|p| p.nickname != "ann"), "{:?}", w.room);

    // The new one stays, also when its links change.
    let dir_of = rooms::room_dir(dir.path(), "movies");
    let newer = sppy_server::tokens::rotate_invite(&dir_of).unwrap();
    eventually_joins(server.local_addr, invite(&newer), "eve", true).await;
    c.send(ClientMsg::Chat { text: "still here".into() }).await;
    c.recv_until(|m| matches!(m, ServerMsg::Event(Event::Chat(c)) if c.text == "still here")).await;
    server.shutdown().await;
}

/// The server stops before it has looked at the files again.
#[tokio::test]
async fn a_room_changed_right_before_the_server_stops_keeps_nothing_of_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    rooms::add(dir.path(), "movies").unwrap();
    let state = rooms::room_dir(dir.path(), "movies").join("state.json");
    for add_again in [true, false] {
        let server = start_server(dir.path(), test_config()).await;
        let _c = ann_in_movies(dir.path(), server.local_addr).await;
        rooms::remove(dir.path(), "movies").unwrap();
        if add_again {
            rooms::add(dir.path(), "movies").unwrap();
        }
        server.shutdown().await;
        assert!(!state.exists(), "added again: {add_again}");
    }
}

/// One movie shared; fingerprints are hashed only much later, so that no scan's own
/// `Library` can stand in for the one a join must bring.
fn with_a_movie(media: &std::path::Path) -> ServerConfig {
    std::fs::write(media.join("Movie.mkv"), b"x").unwrap();
    ServerConfig {
        media: vec![MediaRoot { name: "Movies".into(), path: media.to_path_buf() }],
        hash_delay_ms: 600_000,
        ..test_config()
    }
}

/// The kinds of the messages that carry state, in the order they came, up to the library.
async fn state_until_library(c: &mut TestClient) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    loop {
        let kind = match c.recv().await {
            ServerMsg::InviteToken { .. } => "InviteToken",
            ServerMsg::MediaFolders { .. } => "MediaFolders",
            ServerMsg::Library { .. } => "Library",
            _ => continue,
        };
        kinds.push(kind);
        if kind == "Library" {
            return kinds;
        }
    }
}

#[tokio::test]
async fn a_guest_gets_the_library_right_after_the_welcome() {
    let (dir, media) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let server = start_server(dir.path(), with_a_movie(media.path())).await;
    let (mut c, _) =
        TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "ann")
            .await;
    let ServerMsg::Library { roots } =
        c.recv_until(|m| matches!(m, ServerMsg::Library { .. })).await
    else {
        unreachable!()
    };
    assert!(matches!(&roots[..], [LibraryNode::Dir { name, .. }] if name == "Movies"), "{roots:?}");
    server.shutdown().await;
}

#[tokio::test]
async fn a_host_gets_its_state_in_a_fixed_order() {
    let (dir, media) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let server = start_server(dir.path(), with_a_movie(media.path())).await;
    let tokens = sppy_server::tokens::load(dir.path()).unwrap().expect("tokens");
    let (mut c, _) = TestClient::join(server.local_addr, host(&tokens), "ann").await;
    assert_eq!(state_until_library(&mut c).await, ["InviteToken", "MediaFolders", "Library"]);
    server.shutdown().await;
}

#[tokio::test]
async fn a_resumed_participant_gets_the_library_again() {
    let (dir, media) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let server = start_server(dir.path(), with_a_movie(media.path())).await;
    let (c, w) =
        TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "ann")
            .await;
    drop(c);
    let (mut again, _) = TestClient::join(
        server.local_addr,
        Auth::Resume { session_token: w.session_token.clone() },
        "ann",
    )
    .await;
    assert_eq!(state_until_library(&mut again).await, ["Library"]);
    server.shutdown().await;
}

/// The library is everyone's: a room that opens after the scan has it as well.
#[tokio::test]
async fn a_room_added_while_the_server_runs_can_play_the_library() {
    let (dir, media) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(media.path().join("Movie.mkv"), b"x").unwrap();
    let config = ServerConfig {
        media: vec![MediaRoot { name: "M".into(), path: media.path().into() }],
        ..test_config()
    };
    let server = start_server(dir.path(), config).await;
    let file_id = server.file_id(media.path(), std::path::Path::new("Movie.mkv"));
    // Once the scan is over it brings nothing any more.
    let main = Auth::Invite { token: server.invite_token() };
    let (mut c, _) = TestClient::join(server.local_addr, main, "main").await;
    c.recv_until(|m| matches!(m, ServerMsg::Library { roots } if roots.iter().any(|r| format!("{r:?}").contains("Movie.mkv")))).await;
    let late = rooms::add(dir.path(), "late").unwrap();
    let (mut c, _) = TestClient::join(server.local_addr, host(&late), "ann").await;
    let sources = vec![Source::File { file_id }];
    let req = c.req();
    c.send(ClientMsg::command(req, Action::PlaylistAdd { sources, after: None })).await;
    let answer = c
        .recv_until(|m| match m {
            ServerMsg::Playlist { items } => !items.is_empty(),
            m => matches!(m, ServerMsg::Denied { .. }),
        })
        .await;
    assert!(matches!(answer, ServerMsg::Playlist { .. }), "{answer:?}");
    server.shutdown().await;
}

/// One room whose tokens cannot be read does not keep the others from opening. Once its file
/// is right again, its links work without a restart.
#[tokio::test]
async fn a_broken_room_does_not_stop_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let movies = sppy_server::rooms::add(dir.path(), "movies").unwrap();
    let file = sppy_server::rooms::room_dir(dir.path(), "movies").join("tokens.toml");
    let good = std::fs::read(&file).unwrap();
    std::fs::write(&file, "host = 1").unwrap();
    let started = sppy_server::start(test_config(), dir.path().into()).await;
    let server = started.expect("the main room is fine");
    TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "a").await;

    std::fs::write(&file, good).unwrap();
    let (_b, w) =
        TestClient::join(server.local_addr, Auth::Invite { token: movies.invite }, "b").await;
    assert_eq!(w.room.room_id, RoomId("movies".into()));
    server.shutdown().await;
}

/// Nobody, the host included, could join: said at the start, not to everyone who tries.
#[tokio::test]
async fn a_server_for_nobody_does_not_start() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = sppy_server::ServerConfig { max_participants: 0, ..test_config() };
    let Err(e) = sppy_server::start(cfg, dir.path().into()).await else { panic!("it started") };
    assert!(e.to_string().contains("max_participants"), "{e}");
}

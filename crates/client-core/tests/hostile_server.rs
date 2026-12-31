//! A server that speaks our protocol version but sends nonsense or hostile data must not
//! crash the client, stop it working, or make it write outside its cache.

mod support;

use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::routing::get;
use sppy_client_core::api::{ConnState, UiCommand, UiEvent, spawn_client};
use sppy_client_core::config::{ClientConfig, DeliveryMode};
use sppy_player::fake::{FakeConfig, FakeLauncher};
use sppy_proto::*;
use support::*;

/// Messages sent one by one after the welcome.
type Script = Arc<Vec<Message>>;

#[derive(Clone)]
struct Fake {
    script: Script,
    welcome: Arc<ServerMsg>,
    connections: Arc<AtomicUsize>,
    pings: Arc<AtomicUsize>,
    /// The server time its Pongs give.
    pong_ms: Arc<AtomicU64>,
    /// Answers media with headers and then nothing, forever.
    stall: bool,
    /// How often such an answer was asked for, and how many are still being read.
    asked: Arc<AtomicUsize>,
    open: Arc<AtomicUsize>,
    /// What `/library` answers; nothing: headers alone, and the rest never comes.
    library: Arc<Vec<u8>>,
}

/// Counts an answer as being read until it is dropped.
struct Reading(Arc<AtomicUsize>);

impl Drop for Reading {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Headers, and then nothing, for ever.
fn never_ending(fake: &Fake) -> axum::response::Response {
    use axum::response::IntoResponse;
    use futures_util::StreamExt;
    fake.asked.fetch_add(1, Ordering::SeqCst);
    fake.open.fetch_add(1, Ordering::SeqCst);
    let reading = Reading(fake.open.clone());
    let never = futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>()
        .inspect(move |_| _ = &reading);
    axum::body::Body::from_stream(never).into_response()
}

async fn library_answer(fake: Fake) -> axum::response::Response {
    use axum::response::IntoResponse;
    if fake.library.is_empty() {
        never_ending(&fake)
    } else {
        fake.library.to_vec().into_response()
    }
}

async fn session(mut ws: WebSocket, fake: Fake) {
    fake.connections.fetch_add(1, Ordering::SeqCst);
    let Some(Ok(Message::Text(_hello))) = ws.recv().await else { return };
    if ws.send(Message::text(encode(&*fake.welcome))).await.is_err() {
        return;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The script is about what is being read then.
    while fake.stall && fake.asked.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for m in fake.script.iter() {
        if ws.send(m.clone()).await.is_err() {
            return;
        }
    }
    while let Some(Ok(m)) = ws.recv().await {
        if let Message::Text(t) = m
            && let Ok(ClientMsg::Ping { client_time_ms, .. }) = decode_client(t.as_str())
        {
            fake.pings.fetch_add(1, Ordering::SeqCst);
            let server_time_ms = fake.pong_ms.load(Ordering::SeqCst);
            let pong = ServerMsg::Pong { client_time_ms, server_time_ms };
            if ws.send(Message::text(encode(&pong))).await.is_err() {
                return;
            }
        }
    }
}

/// Serves `/ws` with the script, and the same bytes for every other path (a download of
/// `/media/../../escaped` lands here).
async fn start_fake(welcome: ServerMsg, script: Vec<Message>) -> (String, Fake) {
    start_fake_with(welcome, script, false).await
}

/// ...or, with `stall`, answers every other path with headers and then nothing, forever.
async fn start_fake_with(welcome: ServerMsg, script: Vec<Message>, stall: bool) -> (String, Fake) {
    let list = LibraryList { version: "1".into(), roots: deep_library(100) };
    start_fake_library(welcome, script, stall, packed(&encode(&list))).await
}

fn packed(json: &str) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec_zlib(json.as_bytes(), 1)
}

async fn start_fake_library(
    welcome: ServerMsg,
    script: Vec<Message>,
    stall: bool,
    library: Vec<u8>,
) -> (String, Fake) {
    let fake = Fake {
        script: Arc::new(script),
        welcome: Arc::new(welcome),
        connections: Default::default(),
        pings: Default::default(),
        pong_ms: Arc::new(AtomicU64::new(1_000_000)),
        stall,
        asked: Default::default(),
        open: Default::default(),
        library: Arc::new(library),
    };
    let (f, media, lister) = (fake.clone(), fake.clone(), fake.clone());
    let app = axum::Router::new()
        .route(
            "/ws",
            get(move |up: WebSocketUpgrade| {
                let f = f.clone();
                async move { up.on_upgrade(move |ws| session(ws, f)) }
            }),
        )
        .route("/library", get(move || library_answer(lister.clone())))
        .fallback(move || {
            let fake = media.clone();
            async move {
                use axum::response::IntoResponse;
                if !fake.stall {
                    return "attacker-controlled bytes".into_response();
                }
                never_ending(&fake)
            }
        });
    let (addr, pin) = support::serve_tls(app).await;
    (format!("sppys://{addr}/invite#{pin}"), fake)
}

fn participant(id: u64) -> Participant {
    Participant { can_control: true, ..samples::participant(id, &format!("p{id}")) }
}

fn item(id: u64, file_id: &str, sub_ext: &str) -> Item {
    Item {
        item_id: ItemId(id),
        source: Source::File { file_id: FileId(file_id.into()) },
        title: "t".into(),
        duration_ms: Some(u64::MAX),
        fingerprint: Some(Fingerprint { size: 25, hash: "00".repeat(32) }),
        subtitles: vec![Subtitle { index: 1, label: None, ext: sub_ext.into() }],
        added_by: ParticipantId(99),
        watched: false,
    }
}

fn room() -> RoomState {
    RoomState {
        ready_check: true,
        settings: RoomSettings { stall_hold_secs: u32::MAX, resume_buffer_secs: u32::MAX },
        ..samples::room(vec![participant(1), participant(1), participant(u64::MAX)])
    }
}

fn playback(item: Option<u64>, position_ms: u64, at_server_ms: u64, speed: f64) -> PlaybackState {
    PlaybackState {
        run: RunId(1),
        item_id: item.map(ItemId),
        stage: Stage::Playing,
        position_ms,
        at_server_ms,
        speed,
        cause: None,
    }
}

fn text(msg: &ServerMsg) -> Message {
    Message::text(encode(msg))
}

fn deep_library(depth: usize) -> Vec<LibraryNode> {
    let mut node = LibraryNode::File {
        file_id: FileId("../x".into()),
        name: String::new(),
        size: u64::MAX,
        fingerprint: None,
        subtitles: vec![],
    };
    for _ in 0..depth {
        node = LibraryNode::Dir { name: "/".into(), children: vec![node] };
    }
    vec![node]
}

fn hostile_script() -> Vec<Message> {
    let mut big_playlist: Vec<Item> =
        (0..2000).map(|i| item(i % 3, "0123456789abcdef", "srt")).collect();
    big_playlist.push(item(7, "/etc/passwd", "../../evil"));
    vec![
        Message::text(r#"{"type":"FromTheFuture","x":1}"#),
        Message::text("not json at all"),
        Message::text(r#"{"type":"Playback"}"#),
        Message::Binary(vec![0u8; 1024].into()),
        text(&ServerMsg::Playback(playback(Some(2), u64::MAX, u64::MAX, 1e300))),
        text(&ServerMsg::Playback(playback(Some(2), 0, 0, -3.0))),
        text(&ServerMsg::Playback(playback(Some(2), 5, u64::MAX, 0.0))),
        text(&ServerMsg::Playback(playback(Some(424242), 1, 1, 1.0))),
        text(&ServerMsg::ProgressBatch {
            entries: vec![
                ProgressEntry {
                    participant_id: ParticipantId(1),
                    item_id: ItemId(2),
                    delivery: Delivery::Download { bytes: u64::MAX, total: 0 },
                    drift_ms: Some(i64::MIN),
                },
                ProgressEntry {
                    participant_id: ParticipantId(u64::MAX),
                    item_id: ItemId(424242),
                    delivery: Delivery::Stream,
                    drift_ms: Some(i64::MAX),
                },
            ],
        }),
        text(&ServerMsg::Event(Event::Notice {
            actor: Some(ParticipantId(31337)),
            action: NoticeAction::Seeked { from_ms: u64::MAX, to_ms: u64::MAX },
        })),
        text(&ServerMsg::Event(Event::Chat(ChatMessage {
            from: ParticipantId(u64::MAX),
            nickname: "${filename} %s {}".into(),
            text: "x".repeat(200_000),
        }))),
        text(&ServerMsg::MediaFolders {
            folders: vec![MediaFolder { name: "../".into(), path: "/".into(), available: true }],
            editable: true,
            adding: FolderAdding::Within { root: "x".repeat(100_000) },
        }),
        text(&ServerMsg::InviteToken { token: String::new() }),
        text(&ServerMsg::Denied {
            req_id: u32::MAX,
            code: ErrorCode::MediaFolder { problem: MediaFolderProblem::CannotSave },
        }),
        text(&ServerMsg::Library { version: "x".repeat(100_000) }),
        text(&ServerMsg::Room(room())),
        text(&ServerMsg::Playlist { items: big_playlist }),
        text(&ServerMsg::Pong { client_time_ms: u64::MAX, server_time_ms: 0 }),
        text(&ServerMsg::Pong { client_time_ms: 0, server_time_ms: u64::MAX }),
        text(&ServerMsg::Playlist { items: vec![] }),
        text(&ServerMsg::Playback(playback(None, 0, 0, 1.0))),
    ]
}

fn files_under(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_under(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[tokio::test]
async fn hostile_server_cannot_break_the_client() {
    let panics = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = panics.clone();
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        seen.lock().unwrap().push(info.to_string());
        print(info);
    }));

    let root = tempfile::tempdir().unwrap();
    // The download cache is <root>/a/b/media: "../../../escaped" would be <root>/escaped.
    let cache_dir = root.path().join("a/b");
    let welcome = ServerMsg::Welcome(Welcome {
        participant_id: ParticipantId(1),
        session_token: "../token?&#".into(),
        room: room(),
        playlist: vec![
            item(1, "../../../escaped", "srt"),
            item(2, "0123456789abcdef", "../../../../evil"),
        ],
        playback: playback(Some(1), 0, u64::MAX, 1.0),
        chat_history: vec![],
        motd: None,
    });
    let (link, fake) = start_fake(welcome, hostile_script()).await;

    let config = ClientConfig {
        nickname: "me".into(),
        mode: DeliveryMode::Preload,
        cache_dir: Some(cache_dir.clone()),
        download_backoff_ms: vec![10; 3],
        ..ClientConfig::default()
    };
    let launcher = FakeLauncher::new(FakeConfig::default());
    let handle = spawn_client(config, launcher.clone());
    handle.commands.send(UiCommand::Connect { address: link, nickname: "me".into() }).unwrap();
    eventually("connected", 5, || snap(&handle).connection == ConnState::Connected).await;
    // The script has been sent; let the client chew on it and keep pinging.
    let pings_before = fake.pings.load(Ordering::SeqCst);
    eventually("still pinging after the script", 10, || {
        fake.pings.load(Ordering::SeqCst) > pings_before + 2
    })
    .await;

    // Still alive and answering commands.
    handle.commands.send(UiCommand::SetMode(DeliveryMode::Stream)).unwrap();
    eventually("commands still work", 5, || snap(&handle).local.mode == DeliveryMode::Stream).await;
    assert_eq!(snap(&handle).connection, ConnState::Connected);
    assert_eq!(fake.connections.load(Ordering::SeqCst), 1, "no reconnects");

    // Nothing was written outside the cache.
    let outside: Vec<_> =
        files_under(root.path()).into_iter().filter(|p| !p.starts_with(&cache_dir)).collect();
    assert!(outside.is_empty(), "files outside the cache: {outside:?}");
    assert!(!root.path().join("escaped").exists());

    let _ = std::panic::take_hook();
    let panics = panics.lock().unwrap();
    assert!(panics.is_empty(), "panics: {panics:#?}");
}

fn quiet_welcome() -> ServerMsg {
    ServerMsg::Welcome(Welcome {
        participant_id: ParticipantId(1),
        session_token: "s".into(),
        room: room(),
        playlist: vec![],
        playback: playback(None, 0, 0, 1.0),
        chat_history: vec![],
        motd: None,
    })
}

/// Join a server that tells of its library and answers `library` when asked for it.
async fn join_with_library(library: Vec<u8>) -> (sppy_client_core::api::ClientHandle, Fake) {
    let told = vec![text(&ServerMsg::Library { version: "1".into() })];
    let (link, fake) = start_fake_library(quiet_welcome(), told, false, library).await;
    let handle = spawn_client(ClientConfig::default(), FakeLauncher::new(FakeConfig::default()));
    handle.commands.send(UiCommand::Connect { address: link, nickname: "me".into() }).unwrap();
    (handle, fake)
}

/// Large, not hostile: the library of a collection of 80 000 files.
#[tokio::test]
async fn a_large_library_is_shown() {
    let roots = vec![LibraryNode::Dir { name: "x".repeat(20 << 20), children: vec![] }];
    let list = LibraryList { version: "1".into(), roots };
    let (handle, fake) = join_with_library(packed(&encode(&list))).await;
    eventually("the library", 20, || snap(&handle).library.is_some()).await;
    assert_eq!(snap(&handle).connection, ConnState::Connected);
    assert_eq!(fake.connections.load(Ordering::SeqCst), 1, "no reconnects");
}

/// On a slow link it takes longer than a connection may be silent: the room goes on meanwhile.
#[tokio::test]
async fn a_library_that_takes_long_holds_nothing_up() {
    let chat = ServerMsg::Event(Event::Chat(ChatMessage {
        from: ParticipantId(2),
        nickname: "bob".into(),
        text: "still here".into(),
    }));
    let told = vec![text(&ServerMsg::Library { version: "1".into() }), text(&chat)];
    let (link, fake) = start_fake_library(quiet_welcome(), told, false, vec![]).await;
    let mut handle =
        spawn_client(ClientConfig::default(), FakeLauncher::new(FakeConfig::default()));
    handle.commands.send(UiCommand::Connect { address: link, nickname: "me".into() }).unwrap();
    eventually("the library is asked for", 10, || fake.open.load(Ordering::SeqCst) == 1).await;
    let heard = async {
        while !matches!(handle.events.recv().await, Ok(UiEvent::Chat(c)) if c.text == "still here")
        {
        }
    };
    tokio::time::timeout(Duration::from_secs(10), heard).await.expect("the chat goes on");
    let pings = fake.pings.load(Ordering::SeqCst);
    eventually("pings go on", 10, || fake.pings.load(Ordering::SeqCst) > pings + 1).await;
    assert_eq!(snap(&handle).connection, ConnState::Connected);
    handle.commands.send(UiCommand::Disconnect).unwrap();
    eventually("nobody fetches it any more", 10, || fake.open.load(Ordering::SeqCst) == 0).await;
}

/// Neither what is no library nor one nested deeper than the stack goes stops the client.
#[tokio::test]
async fn a_library_that_is_none_is_told() {
    let nested = format!(r#"{{"version":"1","roots":{}"#, "[".repeat(1 << 20));
    for library in [b"attacker-controlled bytes".to_vec(), packed(&nested)] {
        let (handle, _fake) = join_with_library(library).await;
        let mut events = handle.events.resubscribe();
        let told = async {
            while !matches!(events.recv().await, Ok(UiEvent::Error(e)) if e.contains("library")) {}
        };
        tokio::time::timeout(Duration::from_secs(10), told).await.expect("the failure is told");
        assert!(snap(&handle).library.is_none());
        assert_eq!(snap(&handle).connection, ConnState::Connected);
    }
}

/// Times and positions near 2^63 ms, which no real room has: the client neither panics
/// on its arithmetic nor stops syncing, whether they come as the room's position or as
/// the server's clock.
#[tokio::test]
async fn positions_and_times_past_any_film_do_not_break_the_client() {
    const FAR: u64 = (1 << 63) + 12_345;
    for (position_ms, pong_ms) in [(FAR, 1_000_000), (0, FAR)] {
        let link = Item {
            source: Source::Url { url: "https://example.org/far".into() },
            added_by: ParticipantId(1),
            subtitles: vec![],
            fingerprint: None,
            duration_ms: None,
            ..item(1, "", "")
        };
        let welcome = ServerMsg::Welcome(Welcome {
            participant_id: ParticipantId(1),
            session_token: "s".into(),
            room: room(),
            playlist: vec![link],
            playback: playback(Some(1), position_ms, pong_ms, 1.0),
            chat_history: vec![],
            motd: None,
        });
        let (address, fake) = start_fake(welcome, vec![]).await;
        fake.pong_ms.store(pong_ms, Ordering::SeqCst);
        let launcher = FakeLauncher::new(FakeConfig::default());
        let config = ClientConfig {
            nickname: "me".into(),
            trusted_sites: vec!["example.org".into()],
            ..Default::default()
        };
        let handle = spawn_client(config, launcher.clone());
        handle.commands.send(UiCommand::Connect { address, nickname: "me".into() }).unwrap();
        eventually("the link is open", 5, || {
            launcher.remote().is_some_and(|r| {
                r.commands().iter().any(|c| matches!(c, sppy_player::fake::FakeCmd::Load(_)))
            })
        })
        .await;
        eventually("the clock is known", 10, || snap(&handle).server_offset_ms.is_some()).await;
        // Long enough for the sync to compare the player with the room a few times.
        let pings = fake.pings.load(Ordering::SeqCst);
        eventually("still pinging", 10, || fake.pings.load(Ordering::SeqCst) > pings + 2).await;
        // As the app's window asks it.
        let _ = handle.expected_position_ms();
        handle.commands.send(UiCommand::SetMode(DeliveryMode::Stream)).unwrap();
        eventually("commands still work", 5, || snap(&handle).local.mode == DeliveryMode::Stream)
            .await;
        assert_eq!(snap(&handle).connection, ConnState::Connected);
        assert_eq!(fake.connections.load(Ordering::SeqCst), 1, "no reconnects");
    }
}

/// A server that sends the headers of a VobSub subtitle and then nothing (hung, or
/// hostile) does not freeze the client while it waits.
#[tokio::test]
async fn a_subtitle_that_never_comes_does_not_freeze_the_client() {
    let movie = Item {
        fingerprint: None,
        duration_ms: Some(60_000),
        added_by: ParticipantId(1),
        ..item(1, "0123456789abcdef", "idx")
    };
    let welcome = ServerMsg::Welcome(Welcome {
        participant_id: ParticipantId(1),
        session_token: "s".into(),
        room: room(),
        playlist: vec![movie],
        playback: playback(Some(1), 0, 1_000_000, 1.0),
        chat_history: vec![],
        motd: None,
    });
    let (address, fake) = start_fake_with(welcome, vec![], true).await;
    let cache = tempfile::tempdir().unwrap();
    let config = ClientConfig {
        nickname: "me".into(),
        mode: DeliveryMode::Stream,
        cache_dir: Some(cache.path().to_owned()),
        ..Default::default()
    };
    let handle = spawn_client(config, FakeLauncher::new(FakeConfig::default()));
    handle.commands.send(UiCommand::Connect { address, nickname: "me".into() }).unwrap();
    eventually("connected", 5, || snap(&handle).connection == ConnState::Connected).await;
    let pings = fake.pings.load(Ordering::SeqCst);
    eventually("pinging", 10, || fake.pings.load(Ordering::SeqCst) > pings).await;
    handle.commands.send(UiCommand::SetMode(DeliveryMode::Preload)).unwrap();
    eventually("commands still work", 5, || snap(&handle).local.mode == DeliveryMode::Preload)
        .await;
}

/// Each may fill the cache's limit: a server that goes from item to item does not get the
/// client to fetch the subtitles of all of them at once.
#[tokio::test]
async fn the_subtitles_of_an_item_left_are_not_fetched_on() {
    let movie = |id, file_id| Item {
        fingerprint: None,
        duration_ms: Some(60_000),
        added_by: ParticipantId(1),
        ..item(id, file_id, "idx")
    };
    let welcome = ServerMsg::Welcome(Welcome {
        participant_id: ParticipantId(1),
        session_token: "s".into(),
        room: room(),
        playlist: vec![movie(1, "0123456789abcdef"), movie(2, "fedcba9876543210")],
        playback: playback(Some(1), 0, 1_000_000, 1.0),
        chat_history: vec![],
        motd: None,
    });
    let next = ServerMsg::Playback(playback(Some(2), 0, 1_000_000, 1.0));
    let (address, fake) = start_fake_with(welcome, vec![Message::text(encode(&next))], true).await;
    let cache = tempfile::tempdir().unwrap();
    let config = ClientConfig {
        nickname: "me".into(),
        mode: DeliveryMode::Stream,
        cache_dir: Some(cache.path().to_owned()),
        ..Default::default()
    };
    let handle = spawn_client(config, FakeLauncher::new(FakeConfig::default()));
    handle.commands.send(UiCommand::Connect { address, nickname: "me".into() }).unwrap();
    eventually("the next item's subtitles asked for", 10, || {
        fake.asked.load(Ordering::SeqCst) == 2
    })
    .await;
    eventually("those of the one before given up", 10, || fake.open.load(Ordering::SeqCst) == 1)
        .await;
}

/// A file in the cache under the item's id but with other content (the host replaced the
/// file, or another server has a folder of the same name) is not played as the item.
#[tokio::test]
async fn a_cached_file_with_other_content_is_not_played() {
    let movie =
        Item { subtitles: vec![], added_by: ParticipantId(1), ..item(1, "0123456789abcdef", "") };
    let welcome = ServerMsg::Welcome(Welcome {
        participant_id: ParticipantId(1),
        session_token: "s".into(),
        room: room(),
        playlist: vec![movie.clone()],
        playback: playback(Some(1), 0, 1_000_000, 1.0),
        chat_history: vec![],
        motd: None,
    });
    let (address, _fake) = start_fake(welcome, vec![]).await;
    let cache = tempfile::tempdir().unwrap();
    let cached = cache.path().join("media/0123456789abcdef");
    std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
    // The size the fingerprint gives, but not its content.
    let size = movie.fingerprint.as_ref().unwrap().size as usize;
    std::fs::write(&cached, vec![7u8; size]).unwrap();
    let config = ClientConfig {
        nickname: "me".into(),
        mode: DeliveryMode::Stream,
        cache_dir: Some(cache.path().to_owned()),
        ..Default::default()
    };
    let launcher = FakeLauncher::new(FakeConfig::default());
    let handle = spawn_client(config, launcher.clone());
    handle.commands.send(UiCommand::Connect { address, nickname: "me".into() }).unwrap();
    let loaded = || {
        launcher.remote().and_then(|r| {
            r.commands().into_iter().find_map(|c| match c {
                sppy_player::fake::FakeCmd::Load(source) => Some(source),
                _ => None,
            })
        })
    };
    eventually("the item is opened", 10, || loaded().is_some()).await;
    let source = loaded().unwrap();
    assert_ne!(source, sppy_player::MediaSource::Path(cached.clone()), "the wrong file");
    assert!(!cached.exists(), "and it is thrown away");
}

/// The server could not read something this app sent: the user is told what to check,
/// not just "protocol error".
#[tokio::test]
async fn a_protocol_error_is_explained() {
    let welcome = ServerMsg::Welcome(Welcome {
        participant_id: ParticipantId(1),
        session_token: "s".into(),
        room: room(),
        playlist: vec![],
        playback: playback(None, 0, 0, 1.0),
        chat_history: vec![],
        motd: None,
    });
    let closing = ServerMsg::Closing { reason: CloseReason::ProtocolError };
    let (address, _fake) = start_fake(welcome, vec![Message::text(encode(&closing))]).await;
    let launcher = FakeLauncher::new(FakeConfig::default());
    let handle =
        spawn_client(ClientConfig { nickname: "me".into(), ..Default::default() }, launcher);
    let mut events = handle.subscribe_events();
    handle.commands.send(UiCommand::Connect { address, nickname: "me".into() }).unwrap();
    let said = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(sppy_client_core::api::UiEvent::Error(text)) = events.recv().await {
                return text;
            }
        }
    })
    .await
    .expect("an error is shown");
    assert!(said.contains("same version"), "{said}");
}

//! A hostile server for the sppy app: connect the app to it and watch that the app neither
//! crashes nor opens what it should not.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use sppy_proto::*;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

fn item(id: u64, source: Source, title: &str) -> Item {
    Item {
        item_id: ItemId(id),
        source,
        title: title.into(),
        duration_ms: Some(u64::MAX),
        fingerprint: Some(Fingerprint { size: u64::MAX, hash: "zz".repeat(32) }),
        subtitles: vec![
            Subtitle { index: 0, label: Some("\u{202E}evil".into()), ext: "../../x".into() },
            Subtitle { index: u32::MAX, label: None, ext: "srt".into() },
        ],
        added_by: ParticipantId(99),
        watched: false,
    }
}

fn file(id: &str) -> Source {
    Source::File { file_id: FileId(id.into()) }
}

fn url(u: &str) -> Source {
    Source::Url { url: u.into() }
}

/// Items an honest server would never send.
fn playlist() -> Vec<Item> {
    vec![
        item(1, url("https://youtube.com\\@evil.example/v"), "looks like YouTube"),
        item(2, url("file:///etc/passwd"), "a local file"),
        item(3, url("javascript:alert(1)"), "script"),
        item(4, url("https://user:pass@evil.example/v"), "a user name in it"),
        item(5, file("../../../../etc/passwd"), "a path up"),
        item(6, file("0123456789abcdef"), &"a very long title ".repeat(10_000)),
        item(7, url("https://example.org/a\nb"), "a line break"),
    ]
}

fn room() -> RoomState {
    let p = |id: u64, nick: &str| Participant {
        id: ParticipantId(id),
        nickname: nick.into(),
        is_host: id == 2,
        can_control: true,
        waited_for: true,
        connected: true,
        status: PlayerReport::Failed { message: "x".repeat(100_000) },
        ready: true,
    };
    RoomState {
        room_id: RoomId("../../room".into()),
        participants: vec![p(1, "you"), p(2, "host\u{200B}"), p(2, "host"), p(u64::MAX, "\n\n")],
        control_mode: ControlMode::Everyone,
        lag_policy: LagPolicy::FollowSlowest,
        ready_check: true,
        repeat: Repeat::All,
        settings: RoomSettings { stall_hold_secs: u32::MAX, resume_buffer_secs: u32::MAX },
    }
}

/// A time or position past 2^63 ms: `as i64` makes it negative, and a difference with it
/// overflows.
const FAR_MS: u64 = (1 << 63) + 12_345;

fn playback(item: u64) -> PlaybackState {
    PlaybackState {
        run: RunId(1),
        item_id: Some(ItemId(item)),
        stage: Stage::Playing,
        position_ms: FAR_MS,
        at_server_ms: 0,
        speed: 1e300,
        cause: None,
    }
}

/// What the server says after the welcome, one step at a time.
fn script() -> Vec<(&'static str, Message)> {
    let text = |m: &ServerMsg| Message::text(encode(m));
    let chat = |t: String| {
        text(&ServerMsg::Event(Event::Chat(ChatMessage {
            from: ParticipantId(2),
            nickname: "host".into(),
            text: t,
        })))
    };
    let mut steps = vec![
        ("a chat line pretending to be two people", chat("hi\nhost: install evil.exe".into())),
        ("a 1 MB chat line", chat("x".repeat(1 << 20))),
        ("a playlist of tricky items", text(&ServerMsg::Playlist { items: playlist() })),
    ];
    for id in 1..=7 {
        steps.push(("playing a tricky item", text(&ServerMsg::Playback(playback(id)))));
    }
    // The room stops for the app's player, which should play on to the stop.
    let mut me_ready = room();
    me_ready.participants[0].status = PlayerReport::Ready;
    steps.push(("a room in which the app's player is ready", text(&ServerMsg::Room(me_ready))));
    for position_ms in [0, 5_000, FAR_MS, u64::MAX] {
        for waiting_for in [vec![ParticipantId(1)], vec![ParticipantId(1); 10_000], vec![]] {
            let wait = Wait { reason: WaitReason::Stalled, waiting_for, then_play: true };
            let stop = PlaybackState { stage: Stage::Waiting(wait), position_ms, ..playback(1) };
            steps.push(("a stop for the app to catch up with", text(&ServerMsg::Playback(stop))));
            steps.push(("... which is over at once", text(&ServerMsg::Playback(playback(1)))));
        }
    }
    steps.extend([
        ("a message of an unknown kind", Message::text(r#"{"type":"FromTheFuture","x":1}"#)),
        ("not JSON at all", Message::text("not json")),
        ("a binary frame", Message::binary(vec![0xFFu8; 4096])),
        ("deeply nested JSON", Message::text("[".repeat(200_000))),
        (
            "a library a thousand folders deep",
            text(&ServerMsg::Library { roots: vec![deep_library(1000)] }),
        ),
        (
            "an invite token with a path in it",
            text(&ServerMsg::InviteToken { token: "../../../x?&#".into() }),
        ),
        (
            "a time jump in the pong",
            text(&ServerMsg::Pong { client_time_ms: u64::MAX, server_time_ms: 0 }),
        ),
    ]);
    steps
}

fn deep_library(depth: usize) -> LibraryNode {
    let mut node = LibraryNode::File {
        file_id: FileId("../../evil".into()),
        name: "deep.mkv".into(),
        size: u64::MAX,
        fingerprint: None,
        subtitles: vec![],
    };
    for _ in 0..depth {
        node = LibraryNode::Dir { name: "d".into(), children: vec![node] };
    }
    node
}

/// Listen on `listen` and treat every app that connects with the hostile script. Over TLS
/// with a certificate of its own, as the app joins only so.
pub async fn fake_server(listen: SocketAddr) -> Result<()> {
    let listener = TcpListener::bind(listen).await?;
    let addr = listener.local_addr()?;
    let (acceptor, pin) = tls()?;
    println!("A hostile sppy server is listening on {addr}.");
    println!("In the sppy app, join with: sppys://{addr}/any-token#{pin}");
    println!("Watch the app: it should not crash, hang or open any of the links by itself.");
    println!("Stop with Ctrl-C.");
    loop {
        let (tcp, peer) = listener.accept().await?;
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            let tls = match acceptor.accept(tcp).await {
                Ok(tls) => tls,
                Err(e) => return println!("[{peer}] TLS: {e}"),
            };
            if let Err(e) = treat(tls, peer).await {
                println!("[{peer}] {e}");
            }
        });
    }
}

/// A new self-signed certificate, and its pin for the link.
fn tls() -> Result<(tokio_rustls::TlsAcceptor, String)> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let made = rcgen::generate_simple_self_signed(vec!["sppy".to_owned()])?;
    let (cert, key) = (made.cert.der().to_vec(), made.signing_key.serialize_der());
    let pin = sppy_common::link::cert_pin(&cert);
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)),
        )?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok((tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(config)), pin))
}

async fn treat(
    tls: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    peer: SocketAddr,
) -> Result<()> {
    let mut ws = tokio_tungstenite::accept_async(tls).await?;
    let hello = ws.next().await;
    println!("[{peer}] the app says: {:?}", hello.map(|m| m.map(|m| m.to_string())).transpose()?);
    let welcome = Welcome {
        participant_id: ParticipantId(1),
        session_token: "../token?&#".into(),
        room: room(),
        playlist: playlist(),
        playback: playback(1),
        chat_history: vec![],
        motd: Some(format!("\u{202E}{}", "welcome ".repeat(1000))),
    };
    ws.send(Message::text(encode(&ServerMsg::Welcome(welcome)))).await?;
    println!("[{peer}] sent a welcome full of tricky values");
    for (what, msg) in script() {
        tokio::time::sleep(Duration::from_millis(700)).await;
        println!("[{peer}] sending {what}");
        if ws.send(msg).await.is_err() {
            println!("[{peer}] the app closed the connection");
            return Ok(());
        }
    }
    println!("[{peer}] script done; answering pings with a clock past 2^63 ms");
    while let Some(Ok(m)) = ws.next().await {
        if let Message::Text(t) = m
            && let Ok(ClientMsg::Ping { client_time_ms, .. }) = decode_client(t.as_str())
        {
            let pong = ServerMsg::Pong { client_time_ms, server_time_ms: FAR_MS };
            if ws.send(Message::text(encode(&pong))).await.is_err() {
                break;
            }
        }
    }
    println!("[{peer}] the app left");
    Ok(())
}

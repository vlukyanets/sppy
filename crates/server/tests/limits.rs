//! Connection-level limits: what a stranger or a misbehaving client can hold on the server.

mod common;

use std::time::Duration;

use common::*;
use sppy_proto::*;
use sppy_server::{MAX_MESSAGE_BURST, MAX_NEWCOMERS, MAX_NEWCOMERS_PER_ADDRESS};

/// Connections that show no token may be only so many; once they are, the oldest makes
/// way for the next, which gets in.
#[tokio::test]
async fn the_oldest_silent_connection_makes_way() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    // From several addresses, as no one address may take them all.
    let mut silent = Vec::new();
    for i in 0..MAX_NEWCOMERS {
        let from = 2 + (i / MAX_NEWCOMERS_PER_ADDRESS) as u8;
        silent.push(TestClient::connect_raw_from(server.local_addr, from).await);
    }
    let mut newest = TestClient::connect_raw_from(server.local_addr, 100).await;
    // Closed without a word, unlike one that said nothing for too long (that one hears
    // why).
    let said = tokio::time::timeout(TIMEOUT, silent[0].recv_until_closed()).await;
    assert_eq!(said.expect("still open"), vec![]);
    // The newest still joins.
    newest
        .send(ClientMsg::Hello {
            protocol: PROTOCOL_VERSION,
            auth: Auth::Invite { token: server.invite_token() },
            nickname: "late".into(),
        })
        .await;
    assert!(matches!(newest.recv().await, ServerMsg::Welcome(_)));
    server.shutdown().await;
}

/// One address cannot hold the places of those who have not shown a token yet: one more
/// from it is closed, while others still get in.
#[tokio::test]
async fn one_address_cannot_keep_everyone_from_joining() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let mut silent = Vec::new();
    for _ in 0..MAX_NEWCOMERS_PER_ADDRESS {
        silent.push(TestClient::connect_raw_from(server.local_addr, 7).await);
    }
    assert!(ws_over(server.local_addr, tcp_from(server.local_addr, 7).await).await.is_err());
    assert_eq!(TestClient::handshake_status_from(server.local_addr, 8).await, 101);
    server.shutdown().await;
}

#[tokio::test]
async fn a_flooding_client_is_disconnected() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let (mut host, _) =
        TestClient::join(server.local_addr, Auth::Host { token: server.host_token.clone() }, "h")
            .await;
    let (mut flood, _) =
        TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "f")
            .await;
    for _ in 0..MAX_MESSAGE_BURST * 2 {
        if !flood.try_send(report(RunId(1), PlayerReport::Loading)).await {
            break;
        }
    }
    // The server says why before closing, but a reset may drop that last message.
    flood.recv_until_closed().await;
    host.recv_until(|m| {
        matches!(m, ServerMsg::Room(r) if r.participants.iter().any(|p| p.nickname == "f" && !p.connected))
    })
    .await;
    server.shutdown().await;
}

/// A participant whose app stopped reading must not keep a server task stuck forever with
/// an ever-growing queue of messages for it.
#[tokio::test]
async fn a_client_that_stops_reading_is_disconnected() {
    let dir = tempfile::tempdir().unwrap();
    let config = sppy_server::ServerConfig { ping_timeout_ms: 1_000, ..test_config() };
    let server = start_server(dir.path(), config).await;
    let (host, _) =
        TestClient::join(server.local_addr, Auth::Host { token: server.host_token.clone() }, "h")
            .await;
    // The host reads megabytes every round, which can take longer than the ping timeout
    // on a slow machine: it is kept alive apart from that, or it would be dropped too.
    let mut host = host.keep_alive();
    let (mut stuck, _) =
        TestClient::join(server.local_addr, Auth::Invite { token: server.invite_token() }, "s")
            .await;
    // It keeps pinging, so only the full socket can tell that it is gone.
    let stuck = tokio::spawn(async move {
        loop {
            stuck.send(ClientMsg::ping(0)).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    // Every change sends the whole playlist to everyone. A playlist near its size limit
    // (1 MiB), then moves of one item: a megabyte each that the stuck one never reads.
    let long = |i: u32, j: u32| format!("https://example.org/{i}/{j}/{}", "a".repeat(4000));
    let gone = |m: &ServerMsg| matches!(m, ServerMsg::Room(r) if r.participants.iter().any(|p| p.nickname == "s" && !p.connected));
    let mut disconnected = false;
    for req in 1..=2 {
        host.send(ClientMsg::command(
            req,
            Action::PlaylistAdd {
                sources: (0..60).map(|j| Source::Url { url: long(req, j) }).collect(),
                after: None,
            },
        ));
        host.recv_until(
            |m| matches!(m, ServerMsg::Playlist { items } if items.len() == 60 * req as usize),
        )
        .await;
    }
    let first = ItemId(1);
    for req in 3..200 {
        host.send(ClientMsg::command(req, Action::PlaylistMove { item_id: first, after: None }));
        let answer = host
            .recv_until(|m| {
                gone(m)
                    || matches!(m, ServerMsg::Playlist { .. })
                    || matches!(m, ServerMsg::Denied { req_id, .. } if *req_id == req)
            })
            .await;
        if gone(&answer) {
            disconnected = true;
            break;
        }
        if matches!(answer, ServerMsg::Denied { .. }) {
            // Too many changes at once: the limit lets one more through in a moment.
            tokio::time::sleep(Duration::from_millis(350)).await;
        }
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !disconnected {
        assert!(tokio::time::Instant::now() < deadline, "the stuck client is still connected");
        disconnected = matches!(
            tokio::time::timeout(Duration::from_millis(300), host.recv()).await,
            Ok(m) if gone(&m)
        );
    }
    stuck.abort();
    server.shutdown().await;
}

/// A guest without any rights flips Ready as fast as it may send: the others get the
/// room a few times, not once per flip (with a big playlist, megabytes each time).
#[tokio::test]
async fn flipping_ready_does_not_flood_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let addr = server.local_addr;
    let (mut host, _) =
        TestClient::join(addr, Auth::Host { token: server.host_token.clone() }, "h").await;
    host.send(ClientMsg::command(1, Action::SetControlMode { mode: ControlMode::HostOnly })).await;
    for req in 2..4 {
        let sources = (0..100)
            .map(|j| Source::Url {
                url: format!("https://example.org/{req}/{j}/{}", "a".repeat(2000)),
            })
            .collect();
        host.send(ClientMsg::command(req, Action::PlaylistAdd { sources, after: None })).await;
    }
    host.recv_until(|m| matches!(m, ServerMsg::Playlist { items } if items.len() == 200)).await;
    let (mut guest, w) =
        TestClient::join(addr, Auth::Invite { token: server.invite_token() }, "g").await;
    let (mut carol, _) =
        TestClient::join(addr, Auth::Invite { token: server.invite_token() }, "c").await;
    while tokio::time::timeout(Duration::from_millis(400), carol.recv()).await.is_ok() {}

    for i in 0..190 {
        guest
            .send(ClientMsg::Report(Report {
                run: w.playback.run,
                player: PlayerReport::Loading,
                ready: i % 2 == 0,
                title: None,
                duration_ms: None,
            }))
            .await;
    }
    let mut rooms = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while let Ok(m) = tokio::time::timeout_at(deadline, carol.recv()).await {
        rooms += usize::from(matches!(m, ServerMsg::Room(_)));
    }
    assert!(rooms <= 10, "carol got the room {rooms} times for 190 flips");
    server.shutdown().await;
}

/// Whether the server closes `s` within `secs` (it reads nothing more from it).
async fn closed_within(s: &mut (impl tokio::io::AsyncRead + Unpin), secs: u64) -> bool {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 256];
    loop {
        match tokio::time::timeout(Duration::from_secs(secs), s.read(&mut buf)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return true,
            Ok(Ok(_)) => continue,
            Err(_) => return false,
        }
    }
}

/// A request whose headers never end does not hold its connection for ever: enough of
/// them would use up what the server may have open, for everyone.
#[tokio::test]
async fn headers_that_never_end_are_cut_off() {
    use tokio::io::AsyncWriteExt;
    let dir = tempfile::tempdir().unwrap();
    let config = sppy_server::ServerConfig { header_timeout_ms: 300, ..test_config() };
    let server = start_server(dir.path(), config).await;
    let mut s = tls(tokio::net::TcpStream::connect(server.local_addr).await.unwrap()).await;
    s.write_all(b"GET /ws HTTP/1.1\r\nHost: x\r\n").await.unwrap();
    assert!(closed_within(&mut s, 3).await, "still open");
    server.shutdown().await;
}

/// One address may hold only so many connections; the others still get in.
#[tokio::test]
async fn one_address_cannot_take_every_connection() {
    use tokio::io::AsyncWriteExt;
    let dir = tempfile::tempdir().unwrap();
    let config = sppy_server::ServerConfig { max_connections_per_ip: 4, ..test_config() };
    let server = start_server(dir.path(), config).await;
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(tokio::net::TcpStream::connect(server.local_addr).await.unwrap());
    }
    let mut extra = tokio::net::TcpStream::connect(server.local_addr).await.unwrap();
    assert!(closed_within(&mut extra, 2).await, "a fifth connection is let in");
    drop(held.pop());
    // Once one is gone, a request gets through again.
    let mut s = None;
    for _ in 0..50 {
        let Ok(tcp) = tokio::net::TcpStream::connect(server.local_addr).await else { continue };
        let Ok(Ok(mut c)) = tokio::time::timeout(
            Duration::from_millis(500),
            tokio_rustls::TlsConnector::from(tls_config()).connect(
                rustls::pki_types::ServerName::IpAddress(server.local_addr.ip().into()),
                tcp,
            ),
        )
        .await
        else {
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        };
        c.write_all(b"GET /media/x HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
        let mut buf = [0u8; 12];
        use tokio::io::AsyncReadExt;
        if let Ok(Ok(n)) = tokio::time::timeout(Duration::from_millis(500), c.read(&mut buf)).await
            && n > 0
        {
            s = Some(String::from_utf8_lossy(&buf[..n]).into_owned());
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(s.as_deref(), Some("HTTP/1.1 401"));
    server.shutdown().await;
}

/// Strangers from many addresses, each holding as many connections as it may, that never
/// finish the TLS handshake: those who have a link still get in. Connections that have
/// not shown a token have places of their own, and the oldest of them makes way.
#[tokio::test]
async fn strangers_from_many_addresses_cannot_keep_members_out() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let mut strangers = Vec::new();
    for n in 2..18u8 {
        for _ in 0..64 {
            strangers.push(tcp_from(server.local_addr, n).await);
        }
    }
    let invite = Auth::Invite { token: server.invite_token() };
    let joined = tokio::time::timeout(
        Duration::from_secs(5),
        TestClient::join(server.local_addr, invite.clone(), "member"),
    )
    .await;
    assert!(joined.is_ok(), "the member did not get in");
    let (mut member, _) = joined.unwrap();
    // More strangers do not push out who is in.
    for _ in 0..200 {
        strangers.push(tcp_from(server.local_addr, 20).await);
    }
    member.send(ClientMsg::ping(5)).await;
    member.recv_until(|m| matches!(m, ServerMsg::Pong { client_time_ms: 5, .. })).await;
    server.shutdown().await;
}

/// A connection that fetched media with a valid token holds a member's place: strangers
/// do not push it out, and its next request goes through.
#[tokio::test]
async fn a_media_connection_with_a_token_is_not_pushed_out() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let (_member, welcome) = TestClient::join(
        server.local_addr,
        Auth::Invite { token: server.invite_token() },
        "member",
    )
    .await;
    let request = format!(
        "GET /media/nothing HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\n\r\n",
        welcome.session_token
    );
    let mut media = tls(tcp_from(server.local_addr, 50).await).await;
    let status = async |s: &mut tokio_rustls::client::TlsStream<tokio::net::TcpStream>| {
        s.write_all(request.as_bytes()).await.unwrap();
        let mut buf = [0u8; 512];
        let n = tokio::time::timeout(TIMEOUT, s.read(&mut buf)).await.unwrap().unwrap();
        String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or_default().to_owned()
    };
    // No such file, but the token was good.
    assert_eq!(status(&mut media).await, "HTTP/1.1 404 Not Found");
    let mut strangers = Vec::new();
    for n in 2..2 + (2 * MAX_NEWCOMERS / MAX_NEWCOMERS_PER_ADDRESS) as u8 {
        for _ in 0..MAX_NEWCOMERS_PER_ADDRESS {
            strangers.push(tcp_from(server.local_addr, n).await);
        }
    }
    assert_eq!(status(&mut media).await, "HTTP/1.1 404 Not Found");
    server.shutdown().await;
}

/// Players and downloads open several connections at once, and people behind one router
/// share an address: a burst of them, each showing a token at once, all get answers.
#[tokio::test]
async fn a_burst_of_downloads_from_one_address_is_answered() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let (_member, welcome) = TestClient::join(
        server.local_addr,
        Auth::Invite { token: server.invite_token() },
        "member",
    )
    .await;
    let request = format!(
        "GET /media/nothing HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\n\r\n",
        welcome.session_token
    );
    let tcp: Vec<_> =
        futures_util::future::join_all((0..24).map(|_| tcp_from(server.local_addr, 30))).await;
    let answers = futures_util::future::join_all(tcp.into_iter().map(|tcp| {
        let request = request.clone();
        async move {
            let Ok(Ok(mut s)) = tokio::time::timeout(TIMEOUT, async {
                tokio_rustls::TlsConnector::from(tls_config())
                    .connect(
                        rustls::pki_types::ServerName::IpAddress(
                            std::net::IpAddr::from([127, 0, 0, 1]).into(),
                        ),
                        tcp,
                    )
                    .await
            })
            .await
            else {
                return false;
            };
            if s.write_all(request.as_bytes()).await.is_err() {
                return false;
            }
            let mut buf = [0u8; 64];
            matches!(tokio::time::timeout(TIMEOUT, s.read(&mut buf)).await, Ok(Ok(n)) if n > 0)
        }
    }))
    .await;
    let answered = answers.iter().filter(|a| **a).count();
    assert_eq!(answered, 24, "only {answered} of 24 were answered");
    server.shutdown().await;
}

/// A participant whose address has all the members' places it may stays a newcomer: when
/// newer ones push it out, its connection closes (it may come back), rather than stay open
/// and counted nowhere.
#[tokio::test]
async fn a_participant_without_a_members_place_makes_way_like_a_newcomer() {
    let dir = tempfile::tempdir().unwrap();
    let config = sppy_server::ServerConfig { max_connections_per_ip: 1, ..test_config() };
    let server = start_server(dir.path(), config).await;
    let hello = |nickname: &str| ClientMsg::Hello {
        protocol: PROTOCOL_VERSION,
        auth: Auth::Invite { token: server.invite_token() },
        nickname: nickname.into(),
    };
    let mut a = TestClient::connect_raw_from(server.local_addr, 40).await;
    a.send(hello("a")).await;
    assert!(matches!(a.recv().await, ServerMsg::Welcome(_)));
    let mut b = TestClient::connect_raw_from(server.local_addr, 40).await;
    b.send(hello("b")).await;
    assert!(matches!(b.recv().await, ServerMsg::Welcome(_)));

    let mut strangers = Vec::new();
    for n in 0..MAX_NEWCOMERS as u8 {
        strangers.push(tcp_from(server.local_addr, 100 + n).await);
    }
    b.recv_until_closed().await;
    a.recv_until(|m| {
        matches!(m, ServerMsg::Room(r)
            if r.participants.iter().any(|p| p.nickname == "b" && !p.connected))
    })
    .await;
    server.shutdown().await;
}

/// Each change of a large playlist goes to everyone whole, with a notice. A room full of
/// guests who make all the changes they may at once, and chat, must not have whoever reads
/// slowly let go: here the host, who reads nothing meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn changing_a_large_playlist_does_not_push_out_a_slow_reader() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let host = Auth::Host { token: server.host_token.clone() };
    let (_host, _) = TestClient::join(server.local_addr, host, "h").await;
    let mut guests = Vec::new();
    for name in ["a", "b", "c", "d", "e", "f", "g"] {
        let guest = Auth::Invite { token: server.invite_token() };
        guests.push(TestClient::join(server.local_addr, guest, name).await.0.keep_alive());
    }
    for part in 0..4 {
        let link = |n| format!("https://example.org/{part}/{n}/{}", "a".repeat(1950));
        let sources = (0..64).map(|n| Source::Url { url: link(n) }).collect();
        guests[0].send(ClientMsg::command(part, Action::PlaylistAdd { sources, after: None }));
    }
    guests[0]
        .recv_until(|m| matches!(m, ServerMsg::Playlist { items } if items.len() == 256))
        .await;
    // The first has made four of the changes it may make at once.
    for (guest, moves) in guests.iter().zip([16, 20, 20, 20, 20, 20, 20]) {
        for _ in 0..10 {
            guest.send(ClientMsg::Chat { text: "x".into() });
        }
        for n in 1..=moves {
            let action = Action::PlaylistMove { item_id: ItemId(n), after: None };
            guest.send(ClientMsg::command(100, action));
        }
    }
    // All are done once two of them have been told of the others'.
    for guest in &mut guests[..2] {
        let mut moved = 0;
        while moved < 136 {
            match guest.recv().await {
                ServerMsg::Event(Event::Notice { action, .. }) => {
                    moved += usize::from(matches!(action, NoticeAction::PlaylistMoved { .. }));
                }
                ServerMsg::Room(r) => {
                    assert!(r.participants.iter().all(|p| p.connected), "the host was let go");
                }
                ServerMsg::Denied { code, .. } => panic!("denied: {code:?}"),
                _ => {}
            }
        }
    }
    server.shutdown().await;
}

//! Connection-level limits: what a stranger or a misbehaving client can hold on the server.

mod common;

use std::time::Duration;

use common::*;
use sppy_proto::*;
use sppy_server::{MAX_MESSAGE_BURST, MAX_PENDING_CONNECTIONS, MAX_PENDING_PER_IP};

/// Connections that never say Hello hold a slot for a while; there are only so many slots.
#[tokio::test]
async fn silent_connections_cannot_pile_up() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    // From several addresses, as no one address may take them all.
    let mut silent = Vec::new();
    for i in 0..MAX_PENDING_CONNECTIONS {
        let from = 2 + (i / MAX_PENDING_PER_IP) as u8;
        silent.push(TestClient::connect_raw_from(server.local_addr, from).await);
    }
    assert_eq!(TestClient::handshake_status_from(server.local_addr, 100).await, 503);

    // A closed one frees its slot.
    drop(silent.pop());
    let invite = Auth::Invite { token: server.invite_token() };
    let mut joined = None;
    for _ in 0..50 {
        let tcp = tokio::net::TcpStream::connect(server.local_addr).await.unwrap();
        if let Ok(Ok((ws, _))) =
            tokio::time::timeout(TIMEOUT, ws_over(server.local_addr, tcp)).await
        {
            joined = Some(ws);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(joined.is_some(), "the slot was not freed");
    drop(joined);

    // Joined participants do not take pending slots.
    drop(silent);
    let mut members = Vec::new();
    for i in 0..3 {
        let (c, _) = TestClient::join(server.local_addr, invite.clone(), &format!("p{i}")).await;
        members.push(c);
    }
    server.shutdown().await;
}

/// One address cannot hold the slots of those waiting to join: others still get in.
#[tokio::test]
async fn one_address_cannot_keep_everyone_from_joining() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let mut silent = Vec::new();
    for _ in 0..MAX_PENDING_PER_IP {
        silent.push(TestClient::connect_raw_from(server.local_addr, 7).await);
    }
    assert_eq!(TestClient::handshake_status_from(server.local_addr, 7).await, 503);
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
        if !flood.try_send(ClientMsg::GetLibrary).await {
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
            stuck.send(ClientMsg::Ping { client_time_ms: 0 }).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    // Every change sends the whole playlist to everyone. A playlist near its size limit
    // (1 MiB), then moves of one item: a megabyte each that the stuck one never reads.
    let long = |i: u32, j: u32| format!("https://example.org/{i}/{j}/{}", "a".repeat(4000));
    let gone = |m: &ServerMsg| matches!(m, ServerMsg::Room(r) if r.participants.iter().any(|p| p.nickname == "s" && !p.connected));
    let mut disconnected = false;
    for req in 1..=2 {
        host.send(ClientMsg::PlaylistAdd {
            req_id: req,
            sources: (0..60).map(|j| Source::Url { url: long(req, j) }).collect(),
            after: None,
        });
        host.recv_until(
            |m| matches!(m, ServerMsg::Playlist { items } if items.len() == 60 * req as usize),
        )
        .await;
    }
    let first = ItemId(1);
    for req in 3..200 {
        host.send(ClientMsg::PlaylistMove { req_id: req, item_id: first, after: None });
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
    host.send(ClientMsg::SetControlMode { req_id: 1, mode: ControlMode::HostOnly }).await;
    for req in 2..4 {
        let sources = (0..100)
            .map(|j| Source::Url {
                url: format!("https://example.org/{req}/{j}/{}", "a".repeat(2000)),
            })
            .collect();
        host.send(ClientMsg::PlaylistAdd { req_id: req, sources, after: None }).await;
    }
    host.recv_until(|m| matches!(m, ServerMsg::Playlist { items } if items.len() == 200)).await;
    let (mut guest, _) =
        TestClient::join(addr, Auth::Invite { token: server.invite_token() }, "g").await;
    let (mut carol, _) =
        TestClient::join(addr, Auth::Invite { token: server.invite_token() }, "c").await;
    while tokio::time::timeout(Duration::from_millis(400), carol.recv()).await.is_ok() {}

    for i in 0..190 {
        guest.send(ClientMsg::SetReady { ready: i % 2 == 0 }).await;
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

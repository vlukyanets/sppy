mod common;

use std::time::Duration;

use common::*;
use sppy_client_core::connection::{AuthToken, ConnEvent, SessionToken, spawn_connection};
use sppy_client_core::link::ServerAddress;
use sppy_proto::*;

/// The server at `addr` (directly or through a proxy), its certificate pinned.
fn pinned(addr: std::net::SocketAddr, pin: &str) -> ServerAddress {
    ServerAddress {
        host: addr.ip().to_string(),
        port: addr.port(),
        token: None,
        pin: Some(pin.to_owned()),
    }
}

async fn next_event(h: &mut sppy_client_core::connection::ConnectionHandle) -> ConnEvent {
    tokio::time::timeout(Duration::from_secs(10), h.events.recv())
        .await
        .expect("timed out")
        .expect("connection task alive")
}

async fn wait_connected(h: &mut sppy_client_core::connection::ConnectionHandle) -> Welcome {
    loop {
        if let ConnEvent::Connected { welcome, .. } = next_event(h).await {
            return welcome;
        }
    }
}

#[tokio::test]
async fn connects_and_estimates_clock() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let addr = pinned(server.local_addr, &server.cert_pin);
    let mut h = spawn_connection(addr, AuthToken::Invite(server.invite_token()), "alice".into());
    let w = wait_connected(&mut h).await;
    assert_eq!(w.room.participants[0].nickname, "alice");
    tokio::time::sleep(Duration::from_millis(800)).await;
    let clock = h.clock.lock().unwrap().clone();
    let offset = clock.offset_ms().expect("pings produced samples");
    // Server clock started just before the client: offset ≈ −(client epoch − server start), small.
    assert!(offset.abs() < 5_000, "{offset}");
    assert!(clock.best_rtt_ms().unwrap() < 200);
    server.shutdown().await;
}

#[tokio::test]
async fn forwards_requests_and_messages() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let addr = pinned(server.local_addr, &server.cert_pin);
    let mut h = spawn_connection(addr, AuthToken::Host(server.host_token.clone()), "host".into());
    wait_connected(&mut h).await;
    h.tx.send(ClientMsg::Chat { text: "hi".into() }).unwrap();
    loop {
        if let ConnEvent::Message(ServerMsg::Event(Event::Chat(c))) = next_event(&mut h).await {
            assert_eq!(c.text, "hi");
            break;
        }
    }
    server.shutdown().await;
}

#[tokio::test]
async fn progress_travels_with_the_ping() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let addr = pinned(server.local_addr, &server.cert_pin);
    let mut h = spawn_connection(addr, AuthToken::Host(server.host_token.clone()), "host".into());
    wait_connected(&mut h).await;
    let sources = vec![Source::Url { url: "https://example.org/a".into() }];
    h.tx.send(ClientMsg::command(1, Action::PlaylistAdd { sources, after: None })).unwrap();
    let run = loop {
        if let ConnEvent::Message(ServerMsg::Playback(p)) = next_event(&mut h).await
            && p.item_id.is_some()
        {
            break p.run;
        }
    };
    let delivery = Delivery::Download { bytes: 7, total: 9 };
    h.telemetry.send_replace(Some(Telemetry {
        run,
        delivery: delivery.clone(),
        download_failed: false,
        drift_ms: None,
    }));
    loop {
        if let ConnEvent::Message(ServerMsg::ProgressBatch { entries }) = next_event(&mut h).await {
            assert_eq!(entries[0].delivery, delivery);
            break;
        }
    }
    server.shutdown().await;
}

#[tokio::test]
async fn reconnects_with_resume() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let proxy = Proxy::start(server.local_addr).await;
    let addr = pinned(proxy.addr, &server.cert_pin);
    let mut h = spawn_connection(addr, AuthToken::Invite(server.invite_token()), "alice".into());
    let first = wait_connected(&mut h).await;
    proxy.cut();
    let second = wait_connected(&mut h).await;
    assert_eq!(second.participant_id, first.participant_id);
    server.shutdown().await;
}

#[tokio::test]
async fn rejoins_after_session_expired() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config();
    cfg.resume_grace_secs = 0;
    let server = start_server(dir.path(), cfg).await;
    let proxy = Proxy::start(server.local_addr).await;
    let addr = pinned(proxy.addr, &server.cert_pin);
    let mut h = spawn_connection(addr, AuthToken::Invite(server.invite_token()), "alice".into());
    let first = wait_connected(&mut h).await;
    proxy.cut();
    // Give the server time to notice the drop and expire the session (grace 0).
    tokio::time::sleep(Duration::from_millis(400)).await;
    let second = wait_connected(&mut h).await;
    assert_ne!(second.participant_id, first.participant_id);
    assert_eq!(second.room.participants.iter().filter(|p| p.nickname == "alice").count(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn reconnects_after_server_restart() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let port_addr = server.local_addr;
    let invite = server.invite_token();
    let addr = pinned(port_addr, &server.cert_pin);
    let mut h = spawn_connection(addr, AuthToken::Invite(invite), "alice".into());
    wait_connected(&mut h).await;
    server.shutdown().await;
    let mut cfg = test_config();
    cfg.listen = port_addr;
    let server = start_server(dir.path(), cfg).await;
    let w = wait_connected(&mut h).await;
    assert_eq!(w.room.participants.len(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn bad_token_is_final() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let addr = pinned(server.local_addr, &server.cert_pin);
    let mut h = spawn_connection(addr, AuthToken::Invite("wrong".into()), "alice".into());
    loop {
        match next_event(&mut h).await {
            ConnEvent::Rejected { code, .. } => {
                assert_eq!(code, ErrorCode::BadToken);
                break;
            }
            ConnEvent::Connected { .. } => panic!("must not connect"),
            _ => {}
        }
    }
    // The connection task stops: no reconnect attempts.
    let end = tokio::time::timeout(Duration::from_secs(3), h.events.recv()).await.unwrap();
    assert!(end.is_none());
    server.shutdown().await;
}

#[tokio::test]
async fn reports_reconnecting_when_server_down() {
    let addr = pinned("127.0.0.1:9".parse().unwrap(), "nobody");
    let mut h = spawn_connection(addr, AuthToken::Invite("x".into()), "alice".into());
    match next_event(&mut h).await {
        ConnEvent::Reconnecting { attempt, .. } => assert_eq!(attempt, 1),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn nickname_held_by_a_dropped_session_is_retried() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config();
    cfg.resume_grace_secs = 2;
    let server = start_server(dir.path(), cfg).await;
    // A previous run of the app: its connection dies without a Bye (crash, kill, sleep).
    let proxy = Proxy::start(server.local_addr).await;
    let old = pinned(proxy.addr, &server.cert_pin);
    let mut first = spawn_connection(old, AuthToken::Invite(server.invite_token()), "alice".into());
    wait_connected(&mut first).await;
    drop(proxy);
    drop(first);
    // The restarted app joins with the same nickname right away.
    let addr = pinned(server.local_addr, &server.cert_pin);
    let mut h = spawn_connection(addr, AuthToken::Invite(server.invite_token()), "alice".into());
    loop {
        match next_event(&mut h).await {
            ConnEvent::Connected { welcome, .. } => {
                assert_eq!(welcome.room.participants.len(), 1);
                break;
            }
            ConnEvent::Rejected { code, .. } => panic!("gave up with {code:?}"),
            _ => {}
        }
    }
    server.shutdown().await;
}

/// What the server says to a media request that carries the token in `relay`.
async fn media_status(relay: &sppy_client_core::relay::Relay) -> u16 {
    let url = format!("{}/media/0123456789abcdef", relay.base);
    reqwest::get(url).await.unwrap().status().as_u16()
}

/// Back on a new connection, the new session token is in place before the connection says
/// anything there (which ends the old token): media requests never carry a dead token, even
/// while the session is too busy to look at the welcome.
#[tokio::test]
async fn the_new_session_token_is_in_place_before_the_old_one_ends() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let proxy = Proxy::start(server.local_addr).await;
    let via_proxy = pinned(proxy.addr, &server.cert_pin);
    let mut h = spawn_connection(via_proxy, AuthToken::Invite(server.invite_token()), "a".into());
    let first = wait_connected(&mut h).await.session_token;
    let direct = pinned(server.local_addr, &server.cert_pin);
    let start = |token: SessionToken| {
        sppy_client_core::relay::start(direct.http_base(), direct.pin.as_deref(), token).unwrap()
    };
    let relay = start(h.session_token.clone());
    let old = SessionToken::default();
    old.set(Some(first));
    let old = start(old);
    assert_eq!(media_status(&relay).await, 404, "no such file, but the token is good");

    proxy.cut();
    // From here on nobody reads the connection's events.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while media_status(&old).await != 401 {
        assert!(tokio::time::Instant::now() < deadline, "the old token still works");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(media_status(&relay).await, 404);
    server.shutdown().await;
}

/// The server lets in only so many at once: the app tries again instead of giving up.
#[tokio::test]
async fn a_join_refused_for_too_many_is_tried_again() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let mut refused = false;
    for i in 0..200 {
        let addr = pinned(server.local_addr, &server.cert_pin);
        let invite = AuthToken::Invite(server.invite_token());
        // Dropped at the end of the loop, each leaves the room.
        let mut h = spawn_connection(addr, invite, format!("guest {i}"));
        loop {
            match next_event(&mut h).await {
                ConnEvent::Connected { .. } => break,
                ConnEvent::Reconnecting { reason, .. } => {
                    assert!(reason.contains("too many"), "{reason}");
                    refused = true;
                }
                other => panic!("{other:?}"),
            }
        }
        if refused {
            break;
        }
    }
    assert!(refused, "the limit was never reached");
    server.shutdown().await;
}

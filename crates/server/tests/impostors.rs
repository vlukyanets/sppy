//! Clients of other versions, or ones that claim our version and then misbehave, must not
//! crash the server or spoil the room for everyone else.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use sppy_proto::*;

fn hello_json(protocol: u32, token: &str, extra: &str) -> String {
    format!(
        r#"{{"type":"Hello","protocol":{protocol},"room":"main","auth":{{"kind":"Invite","token":"{token}"}},"nickname":"n{protocol}","client":"other/9"{extra}}}"#
    )
}

#[tokio::test]
async fn other_versions_and_impostors_do_not_affect_the_room() {
    let panics = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = panics.clone();
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        seen.lock().unwrap().push(info.to_string());
        print(info);
    }));

    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let (mut host, _) =
        TestClient::join(server.local_addr, Auth::Host { token: server.host_token.clone() }, "h")
            .await;
    let invite = server.invite_token();
    host.send(ClientMsg::command(
        1,
        Action::PlaylistAdd {
            sources: vec![Source::Url { url: "https://example.org/movie.mkv".into() }],
            after: None,
        },
    ))
    .await;
    host.recv_until(|m| matches!(m, ServerMsg::Playlist { items } if items.len() == 1)).await;

    // Any other version is refused with ours in the answer.
    for protocol in [0, 1, 2, PROTOCOL_VERSION + 1, u32::MAX] {
        let mut c = TestClient::connect_raw(server.local_addr).await;
        c.send_raw(&hello_json(protocol, &invite, "")).await;
        let rest = c.recv_until_closed().await;
        assert!(
            matches!(
                rest.first(),
                Some(ServerMsg::Reject {
                    code: ErrorCode::VersionMismatch { server_protocol: PROTOCOL_VERSION },
                    ..
                })
            ),
            "v{protocol}: {rest:?}"
        );
    }

    // A newer client that claims our version: unknown fields are ignored, it joins...
    let mut imp = TestClient::connect_raw(server.local_addr).await;
    imp.send_raw(&hello_json(PROTOCOL_VERSION, &invite, r#","capabilities":["v9"]"#)).await;
    assert!(matches!(imp.recv().await, ServerMsg::Welcome(_)));
    // ...and whatever it sends cannot break the room.
    let nasty = vec![
        ClientMsg::command(1, Action::Seek { position_ms: u64::MAX }),
        ClientMsg::command(2, Action::Play { position_ms: Some(u64::MAX) }),
        ClientMsg::command(3, Action::Pause { position_ms: Some(u64::MAX) }),
        ClientMsg::command(4, Action::SetSpeed { speed: 1e300 }),
        ClientMsg::command(5, Action::SetSpeed { speed: -1.0 }),
        ClientMsg::command(6, Action::SetSpeed { speed: 0.0 }),
        ClientMsg::command(
            7,
            Action::PlaylistAdd {
                sources: vec![
                    Source::File { file_id: FileId("../../etc/passwd".into()) },
                    Source::Url { url: "javascript:alert(1)".into() },
                ],
                after: Some(ItemId(u64::MAX)),
            },
        ),
        ClientMsg::command(
            8,
            Action::PlaylistMove { item_id: ItemId(u64::MAX), after: Some(ItemId(0)) },
        ),
        ClientMsg::command(9, Action::PlaylistSelect { item_id: ItemId(u64::MAX) }),
        ClientMsg::command(10, Action::PlaylistRemove { item_id: ItemId(u64::MAX) }),
        ClientMsg::Report(Report {
            run: RunId(1),
            player: PlayerReport::Ready,
            ready: true,
            title: Some("x".repeat(100_000)),
            duration_ms: Some(u64::MAX),
        }),
        ClientMsg::Ping {
            client_time_ms: u64::MAX,
            telemetry: Some(Telemetry {
                run: RunId(1),
                delivery: Delivery::Download { bytes: u64::MAX, total: 0 },
                download_failed: true,
                drift_ms: Some(i64::MIN),
            }),
        },
        report(RunId(u64::MAX), PlayerReport::Ended),
        ClientMsg::Chat { text: "x".repeat(100_000) },
        ClientMsg::command(11, Action::SetControlMode { mode: ControlMode::HostOnly }),
        ClientMsg::command(12, Action::Kick { participant_id: ParticipantId(1) }),
        ClientMsg::command(
            13,
            Action::SetCanControl { participant_id: ParticipantId(1), allowed: false },
        ),
        ClientMsg::command(14, Action::RotateInvite),
        ClientMsg::command(15, Action::RescanLibrary),
        ClientMsg::command(16, Action::StartWithoutWaiting),
        ClientMsg::command(19, Action::SetWait { participant_id: ParticipantId(1), wait: false }),
        ClientMsg::command(17, Action::AddMediaFolder { path: "/".into(), name: None }),
        ClientMsg::command(18, Action::RemoveMediaFolder { name: "x".into() }),
        ClientMsg::Hello {
            protocol: PROTOCOL_VERSION,
            auth: Auth::Host { token: "guess".into() },
            nickname: "again".into(),
        },
    ];
    for m in nasty {
        imp.send(m).await;
    }
    let rest = imp.recv_until_closed().await;
    assert!(rest.contains(&ServerMsg::Closing { reason: CloseReason::ProtocolError }));

    // A message from the future closes that connection only.
    let (mut fut, _) =
        TestClient::join(server.local_addr, Auth::Invite { token: invite.clone() }, "f").await;
    fut.send_raw(r#"{"type":"FromTheFuture","x":1}"#).await;
    let rest = fut.recv_until_closed().await;
    assert!(rest.contains(&ServerMsg::Closing { reason: CloseReason::ProtocolError }));

    // The host is still in charge and the room still works.
    host.send(ClientMsg::ping(7)).await;
    host.recv_until(|m| matches!(m, ServerMsg::Pong { client_time_ms: 7, .. })).await;
    host.send(ClientMsg::command(100, Action::SetSpeed { speed: 1.5 })).await;
    host.recv_until(|m| matches!(m, ServerMsg::Playback(p) if p.speed == 1.5)).await;
    let (_late, welcome) =
        TestClient::join(server.local_addr, Auth::Invite { token: invite }, "late").await;
    assert_eq!(welcome.room.control_mode, ControlMode::Everyone, "the guest changed nothing");
    assert!(welcome.room.participants.iter().any(|p| p.is_host && p.connected));
    assert!(welcome.room.participants.iter().all(|p| !p.can_control), "no rights changed");
    assert!(
        welcome.playlist.iter().all(|i| match &i.source {
            Source::File { file_id } => file_id.is_well_formed(),
            Source::Url { url } => url.starts_with("https://") || url.starts_with("http://"),
        }),
        "nothing bogus was added: {:?}",
        welcome.playlist
    );
    server.shutdown().await;

    let _ = std::panic::take_hook();
    let panics = panics.lock().unwrap();
    assert!(panics.is_empty(), "panics: {panics:#?}");
}

/// One message the server cannot read closes that connection; the client may come back
/// with its session, but after three in a minute the session is gone: only the invite
/// link lets it in again, as a newcomer.
#[tokio::test]
async fn a_client_that_keeps_sending_garbage_loses_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let invite = Auth::Invite { token: server.invite_token() };
    let (mut c, welcome) = TestClient::join(server.local_addr, invite, "g").await;
    let mut session = welcome.session_token;
    for round in 0..3 {
        c.send_raw("{not json").await;
        let rest = c.recv_until_closed().await;
        assert!(rest.contains(&ServerMsg::Closing { reason: CloseReason::ProtocolError }));
        let resume = Auth::Resume { session_token: session.clone() };
        let (again, first) = TestClient::hello(server.local_addr, resume, "g").await;
        if round < 2 {
            // Each resume hands out the token for the next one.
            let ServerMsg::Welcome(w) = first else { panic!("round {round}: {first:?}") };
            session = w.session_token;
            c = again;
        } else {
            assert!(
                matches!(first, ServerMsg::Reject { code: ErrorCode::SessionExpired, .. }),
                "{first:?}"
            );
        }
    }
    server.shutdown().await;
}

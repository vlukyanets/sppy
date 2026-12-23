use sppy_proto::*;

fn item() -> Item {
    Item {
        item_id: ItemId(3),
        source: Source::File { file_id: FileId("0123456789abcdef".into()) },
        title: "Movie".into(),
        duration_ms: Some(5_400_000),
        fingerprint: Some(Fingerprint { size: 1_000_000, hash: "ab".repeat(32) }),
        subtitles: vec![Subtitle { index: 0, label: Some("en".into()), ext: "srt".into() }],
        added_by: ParticipantId(1),
        watched: true,
    }
}

fn room() -> RoomState {
    RoomState {
        room_id: RoomId::main(),
        participants: vec![Participant {
            id: ParticipantId(1),
            nickname: "alice".into(),
            is_host: true,
            can_control: true,
            waited_for: true,
            connected: true,
            status: PlayerReport::Ready,
            ready: true,
        }],
        control_mode: ControlMode::Selected,
        lag_policy: LagPolicy::default(),
        ready_check: true,
        repeat: Repeat::All,
        settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
    }
}

fn playback() -> PlaybackState {
    let wait =
        Wait { reason: WaitReason::Stalled, waiting_for: vec![ParticipantId(2)], then_play: true };
    PlaybackState {
        run: RunId(5),
        item_id: Some(ItemId(3)),
        stage: Stage::Waiting(wait),
        position_ms: 120_000,
        at_server_ms: 42_000,
        speed: 1.0,
        cause: Some(Cause { participant_id: ParticipantId(1), req_id: 9 }),
    }
}

fn chat() -> ChatMessage {
    ChatMessage { from: ParticipantId(2), nickname: "bob".into(), text: "hi".into() }
}

fn client_samples() -> Vec<(&'static str, ClientMsg)> {
    vec![
        (
            "Hello",
            ClientMsg::Hello {
                protocol: PROTOCOL_VERSION,
                auth: Auth::Invite { token: "tok".into() },
                nickname: "alice".into(),
            },
        ),
        (
            "HelloResume",
            ClientMsg::Hello {
                protocol: PROTOCOL_VERSION,
                auth: Auth::Resume { session_token: "sess".into() },
                nickname: "alice".into(),
            },
        ),
        ("Ping", ClientMsg::ping(123)),
        ("Bye", ClientMsg::Bye),
        ("Play", ClientMsg::command_in(RunId(5), 1, Action::Play { position_ms: Some(1000) })),
        ("Pause", ClientMsg::command(2, Action::Pause { position_ms: None })),
        ("PauseAt", ClientMsg::command_in(RunId(5), 2, Action::Pause { position_ms: Some(1000) })),
        ("Seek", ClientMsg::command_in(RunId(5), 3, Action::Seek { position_ms: 120_000 })),
        ("SetSpeed", ClientMsg::command(4, Action::SetSpeed { speed: 1.25 })),
        (
            "PlaylistAdd",
            ClientMsg::command(
                5,
                Action::PlaylistAdd {
                    sources: vec![
                        Source::File { file_id: FileId("0123456789abcdef".into()) },
                        Source::Url { url: "https://example.com/v".into() },
                    ],
                    after: Some(ItemId(3)),
                },
            ),
        ),
        ("PlaylistRemove", ClientMsg::command(6, Action::PlaylistRemove { item_id: ItemId(3) })),
        (
            "PlaylistMove",
            ClientMsg::command(7, Action::PlaylistMove { item_id: ItemId(3), after: None }),
        ),
        ("PlaylistSelect", ClientMsg::command(8, Action::PlaylistSelect { item_id: ItemId(3) })),
        (
            "Report",
            ClientMsg::Report(Report {
                run: RunId(5),
                player: PlayerReport::Ready,
                ready: true,
                title: Some("Clip".into()),
                duration_ms: Some(5_400_000),
            }),
        ),
        (
            "ReportFailed",
            ClientMsg::Report(Report {
                run: RunId(5),
                player: PlayerReport::Failed { message: "boom".into() },
                ready: false,
                title: None,
                duration_ms: None,
            }),
        ),
        (
            "PingTelemetry",
            ClientMsg::Ping {
                client_time_ms: 123,
                telemetry: Some(Telemetry {
                    run: RunId(5),
                    delivery: Delivery::Download { bytes: 10, total: 100 },
                    download_failed: false,
                    drift_ms: Some(-40),
                }),
            },
        ),
        ("Chat", ClientMsg::Chat { text: "hi".into() }),
        (
            "SetControlMode",
            ClientMsg::command(9, Action::SetControlMode { mode: ControlMode::HostOnly }),
        ),
        (
            "SetLagPolicy",
            ClientMsg::command(11, Action::SetLagPolicy { policy: LagPolicy::FollowSlowest }),
        ),
        ("SetReadyCheck", ClientMsg::command(12, Action::SetReadyCheck { on: true })),
        ("PlaylistShuffle", ClientMsg::command(13, Action::PlaylistShuffle)),
        (
            "SetWatched",
            ClientMsg::command(14, Action::SetWatched { item_id: ItemId(3), watched: false }),
        ),
        ("SetRepeat", ClientMsg::command(15, Action::SetRepeat { repeat: Repeat::One })),
        (
            "SetCanControl",
            ClientMsg::command(
                10,
                Action::SetCanControl { participant_id: ParticipantId(2), allowed: true },
            ),
        ),
        ("Kick", ClientMsg::command(11, Action::Kick { participant_id: ParticipantId(2) })),
        ("RotateInvite", ClientMsg::command(12, Action::RotateInvite)),
        ("RescanLibrary", ClientMsg::command(13, Action::RescanLibrary)),
        (
            "SetWait",
            ClientMsg::command(
                15,
                Action::SetWait { participant_id: ParticipantId(2), wait: false },
            ),
        ),
        ("StartWithoutWaiting", ClientMsg::command(14, Action::StartWithoutWaiting)),
        (
            "AddMediaFolder",
            ClientMsg::command(
                15,
                Action::AddMediaFolder { path: "/srv/series".into(), name: Some("Series".into()) },
            ),
        ),
        (
            "RemoveMediaFolder",
            ClientMsg::command(16, Action::RemoveMediaFolder { name: "Series".into() }),
        ),
    ]
}

fn server_samples() -> Vec<(&'static str, ServerMsg)> {
    vec![
        (
            "Welcome",
            ServerMsg::Welcome(Welcome {
                participant_id: ParticipantId(1),
                session_token: "sess".into(),
                room: room(),
                playlist: vec![item()],
                playback: playback(),
                chat_history: vec![chat()],
                motd: Some("Movie night at 9".into()),
            }),
        ),
        (
            "Reject",
            ServerMsg::Reject {
                code: ErrorCode::VersionMismatch { server_protocol: 1 },
                message: "update".into(),
            },
        ),
        ("Pong", ServerMsg::Pong { client_time_ms: 123, server_time_ms: 42_000 }),
        ("Playback", ServerMsg::Playback(playback())),
        (
            "PlaybackPlaying",
            ServerMsg::Playback(PlaybackState { stage: Stage::Playing, ..playback() }),
        ),
        (
            "PlaybackPaused",
            ServerMsg::Playback(PlaybackState { stage: Stage::Paused, ..playback() }),
        ),
        (
            "PlaybackEmpty",
            ServerMsg::Playback(PlaybackState {
                run: RunId(6),
                item_id: None,
                stage: Stage::Empty,
                position_ms: 0,
                at_server_ms: 42_000,
                speed: 1.0,
                cause: None,
            }),
        ),
        ("Room", ServerMsg::Room(room())),
        ("Playlist", ServerMsg::Playlist { items: vec![item()] }),
        ("ItemChanged", ServerMsg::ItemChanged { item: item() }),
        (
            "ProgressBatch",
            ServerMsg::ProgressBatch {
                entries: vec![ProgressEntry {
                    participant_id: ParticipantId(2),
                    item_id: ItemId(3),
                    delivery: Delivery::Stream,
                    drift_ms: Some(-12),
                }],
            },
        ),
        ("EventChat", ServerMsg::Event(Event::Chat(chat()))),
        (
            "EventNotice",
            ServerMsg::Event(Event::Notice {
                actor: Some(ParticipantId(1)),
                action: NoticeAction::Seeked { from_ms: 1_000, to_ms: 60_000 },
            }),
        ),
        (
            "EventNoticeWentBackFor",
            ServerMsg::Event(Event::Notice {
                actor: None,
                action: NoticeAction::WentBackFor {
                    participant_id: ParticipantId(2),
                    back_ms: 1_500,
                },
            }),
        ),
        (
            "EventNoticeReadyChanged",
            ServerMsg::Event(Event::Notice {
                actor: Some(ParticipantId(2)),
                action: NoticeAction::ReadyChanged { ready: true },
            }),
        ),
        (
            "EventNoticePlaylistShuffled",
            ServerMsg::Event(Event::Notice {
                actor: Some(ParticipantId(1)),
                action: NoticeAction::PlaylistShuffled,
            }),
        ),
        (
            "EventNoticeRepeatChanged",
            ServerMsg::Event(Event::Notice {
                actor: Some(ParticipantId(1)),
                action: NoticeAction::RepeatChanged { repeat: Repeat::All },
            }),
        ),
        (
            "EventNoticeReadyCheckChanged",
            ServerMsg::Event(Event::Notice {
                actor: Some(ParticipantId(1)),
                action: NoticeAction::ReadyCheckChanged { on: true },
            }),
        ),
        (
            "EventNoticeWaitChanged",
            ServerMsg::Event(Event::Notice {
                actor: Some(ParticipantId(1)),
                action: NoticeAction::WaitChanged { participant_id: ParticipantId(2), wait: false },
            }),
        ),
        (
            "EventNoticeKeepsDelaying",
            ServerMsg::Event(Event::Notice {
                actor: None,
                action: NoticeAction::KeepsDelaying { participant_id: ParticipantId(2) },
            }),
        ),
        (
            "EventNoticeLagPolicyChanged",
            ServerMsg::Event(Event::Notice {
                actor: Some(ParticipantId(1)),
                action: NoticeAction::LagPolicyChanged { policy: LagPolicy::FollowSlowest },
            }),
        ),
        ("Denied", ServerMsg::Denied { req_id: 4, code: ErrorCode::NotPermitted }),
        ("DeniedRunOver", ServerMsg::Denied { req_id: 5, code: ErrorCode::RunOver }),
        (
            "Library",
            ServerMsg::Library {
                roots: vec![LibraryNode::Dir {
                    name: "Movies".into(),
                    children: vec![LibraryNode::File {
                        file_id: FileId("0123456789abcdef".into()),
                        name: "Movie.mkv".into(),
                        size: 1_000_000,
                        fingerprint: None,
                        subtitles: vec![],
                    }],
                }],
            },
        ),
        ("InviteToken", ServerMsg::InviteToken { token: "tok".into() }),
        (
            "MediaFolders",
            ServerMsg::MediaFolders {
                folders: vec![MediaFolder {
                    name: "Movies".into(),
                    path: "/srv/movies".into(),
                    available: true,
                }],
                editable: true,
                adding: FolderAdding::Within { root: "/srv".into() },
            },
        ),
        (
            "DeniedMediaFolder",
            ServerMsg::Denied {
                req_id: 15,
                code: ErrorCode::MediaFolder { problem: MediaFolderProblem::NotFound },
            },
        ),
        (
            "DeniedPlaylistFull",
            ServerMsg::Denied { req_id: 16, code: ErrorCode::PlaylistFull { max_items: 1000 } },
        ),
        (
            "DeniedPlaylistTooBig",
            ServerMsg::Denied {
                req_id: 17,
                code: ErrorCode::PlaylistTooBig { max_bytes: 1 << 20 },
            },
        ),
        ("Closing", ServerMsg::Closing { reason: CloseReason::Kicked }),
    ]
}

#[test]
fn golden_client_messages() {
    for (name, msg) in client_samples() {
        insta::assert_json_snapshot!(format!("client_{name}"), msg);
    }
}

#[test]
fn golden_server_messages() {
    for (name, msg) in server_samples() {
        insta::assert_json_snapshot!(format!("server_{name}"), msg);
    }
}

#[test]
fn roundtrip_all() {
    for (name, msg) in client_samples() {
        let text = encode(&msg);
        assert_eq!(decode_client(&text).unwrap(), msg, "{name}");
    }
    for (name, msg) in server_samples() {
        let text = encode(&msg);
        let back: ServerMsg = serde_json::from_str(&text).unwrap();
        assert_eq!(back, msg, "{name}");
    }
}

#[test]
fn seek_wire_format() {
    assert_eq!(
        encode(&ClientMsg::command_in(RunId(5), 7, Action::Seek { position_ms: 120000 })),
        r#"{"type":"Command","req_id":7,"run":5,"action":{"kind":"Seek","position_ms":120000}}"#
    );
}

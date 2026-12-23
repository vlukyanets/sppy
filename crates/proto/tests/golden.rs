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
            connected: true,
            status: MediaStatus::Ready { duration_ms: Some(5_400_000), title: None },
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
        ("Ping", ClientMsg::Ping { client_time_ms: 123 }),
        ("Bye", ClientMsg::Bye),
        ("Play", ClientMsg::Play { req_id: 1, position_ms: Some(1000) }),
        ("Pause", ClientMsg::Pause { req_id: 2, position_ms: None }),
        ("Seek", ClientMsg::Seek { req_id: 3, position_ms: 120_000 }),
        ("SetSpeed", ClientMsg::SetSpeed { req_id: 4, speed: 1.25 }),
        (
            "PlaylistAdd",
            ClientMsg::PlaylistAdd {
                req_id: 5,
                sources: vec![
                    Source::File { file_id: FileId("0123456789abcdef".into()) },
                    Source::Url { url: "https://example.com/v".into() },
                ],
                after: Some(ItemId(3)),
            },
        ),
        ("PlaylistRemove", ClientMsg::PlaylistRemove { req_id: 6, item_id: ItemId(3) }),
        ("PlaylistMove", ClientMsg::PlaylistMove { req_id: 7, item_id: ItemId(3), after: None }),
        ("PlaylistSelect", ClientMsg::PlaylistSelect { req_id: 8, item_id: ItemId(3) }),
        (
            "SetStatus",
            ClientMsg::SetStatus {
                item_id: ItemId(3),
                status: MediaStatus::Failed { message: "boom".into() },
            },
        ),
        (
            "Progress",
            ClientMsg::Progress {
                item_id: ItemId(3),
                delivery: Delivery::Download { bytes: 10, total: 100 },
                drift_ms: None,
            },
        ),
        ("ItemEnded", ClientMsg::ItemEnded { item_id: ItemId(3) }),
        ("Chat", ClientMsg::Chat { text: "hi".into() }),
        ("SetControlMode", ClientMsg::SetControlMode { req_id: 9, mode: ControlMode::HostOnly }),
        ("SetLagPolicy", ClientMsg::SetLagPolicy { req_id: 11, policy: LagPolicy::FollowSlowest }),
        ("SetReadyCheck", ClientMsg::SetReadyCheck { req_id: 12, on: true }),
        ("SetReady", ClientMsg::SetReady { ready: true }),
        ("PlaylistShuffle", ClientMsg::PlaylistShuffle { req_id: 13 }),
        ("SetWatched", ClientMsg::SetWatched { req_id: 14, item_id: ItemId(3), watched: false }),
        ("SetRepeat", ClientMsg::SetRepeat { req_id: 15, repeat: Repeat::One }),
        (
            "SetCanControl",
            ClientMsg::SetCanControl {
                req_id: 10,
                participant_id: ParticipantId(2),
                allowed: true,
            },
        ),
        ("Kick", ClientMsg::Kick { req_id: 11, participant_id: ParticipantId(2) }),
        ("RotateInvite", ClientMsg::RotateInvite { req_id: 12 }),
        ("RescanLibrary", ClientMsg::RescanLibrary { req_id: 13 }),
        ("StartWithoutWaiting", ClientMsg::StartWithoutWaiting { req_id: 14 }),
        (
            "AddMediaFolder",
            ClientMsg::AddMediaFolder {
                req_id: 15,
                path: "/srv/series".into(),
                name: Some("Series".into()),
            },
        ),
        ("RemoveMediaFolder", ClientMsg::RemoveMediaFolder { req_id: 16, name: "Series".into() }),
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
            "EventNoticeLagPolicyChanged",
            ServerMsg::Event(Event::Notice {
                actor: Some(ParticipantId(1)),
                action: NoticeAction::LagPolicyChanged { policy: LagPolicy::FollowSlowest },
            }),
        ),
        ("Denied", ServerMsg::Denied { req_id: 4, code: ErrorCode::NotPermitted }),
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
        encode(&ClientMsg::Seek { req_id: 7, position_ms: 120000 }),
        r#"{"type":"Seek","req_id":7,"position_ms":120000}"#
    );
}

#[test]
fn req_id_accessor() {
    assert_eq!(ClientMsg::Seek { req_id: 7, position_ms: 0 }.req_id(), Some(7));
    assert_eq!(ClientMsg::Chat { text: "x".into() }.req_id(), None);
}

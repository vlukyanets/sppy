use sppy_proto::*;

fn playback(position_ms: u64, at_server_ms: u64, stage: Stage, speed: f64) -> PlaybackState {
    PlaybackState {
        run: RunId(1),
        item_id: Some(ItemId(1)),
        stage,
        position_ms,
        at_server_ms,
        speed,
        cause: None,
    }
}

#[test]
fn expected_position_moves_only_while_playing() {
    let waiting = Stage::Waiting(Wait {
        reason: WaitReason::ItemStart,
        waiting_for: vec![ParticipantId(2)],
        then_play: true,
    });
    for (case, stage, speed, now, expected) in [
        ("playing", Stage::Playing, 1.0, 3500, 7500),
        ("playing faster", Stage::Playing, 1.5, 3500, 8750),
        ("a clock behind the start", Stage::Playing, 1.0, 500, 5000),
        ("paused", Stage::Paused, 1.0, 9000, 5000),
        ("waiting", waiting.clone(), 1.0, 9000, 5000),
    ] {
        let p = playback(5000, 1000, stage, speed);
        assert_eq!(p.expected_position_ms(now), expected, "{case}");
    }
    let p = playback(5000, 1000, waiting, 1.0);
    assert!(!p.is_playing() && p.wants_to_play());
}

#[test]
fn file_ids_and_subtitle_extensions_must_be_safe_as_file_names() {
    assert!(FileId("0123456789abcdef".into()).is_well_formed());
    for bad in [
        "",
        "0123456789abcde",
        "0123456789abcdef0",
        "0123456789ABCDEF",
        "../../etc/passwd",
        "/etc/passwd",
        "0123456789abcd/f",
        "..",
        "0123456789abcde\u{e9}",
    ] {
        assert!(!FileId(bad.into()).is_well_formed(), "{bad:?}");
    }
    let sub = |ext: &str| Subtitle { index: 1, label: None, ext: ext.into() };
    for good in ["srt", "ass", "idx", "sup", "webvtt"] {
        assert!(sub(good).is_well_formed(), "{good}");
    }
    for bad in ["", "../x", "s/rt", "srt\\x", ".srt", "toolongextension", "sr t"] {
        assert!(!sub(bad).is_well_formed(), "{bad:?}");
    }
}

#[test]
fn rights_follow_the_control_mode() {
    let person = |id, is_host, can_control| Participant {
        id: ParticipantId(id),
        nickname: format!("p{id}"),
        is_host,
        can_control,
        waited_for: true,
        connected: true,
        status: PlayerReport::Loading,
        ready: false,
    };
    // Who may control: the host, a guest, a guest who was given control.
    for (mode, control) in [
        (ControlMode::Everyone, [true, true, true]),
        (ControlMode::HostOnly, [true, false, false]),
        (ControlMode::Selected, [true, false, true]),
    ] {
        let room = RoomState {
            room_id: RoomId::main(),
            participants: vec![
                person(1, true, false),
                person(2, false, false),
                person(3, false, true),
            ],
            control_mode: mode,
            lag_policy: LagPolicy::default(),
            ready_check: false,
            repeat: Repeat::Off,
            settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
        };
        let who = |right| [1, 2, 3].map(|id| room.allows(ParticipantId(id), right));
        assert_eq!(who(Right::Control), control, "{mode:?}");
        assert_eq!(who(Right::Host), [true, false, false], "{mode:?}");
        assert!(!room.allows(ParticipantId(4), Right::Control), "nobody unknown");
    }
}

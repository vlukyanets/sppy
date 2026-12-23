use serde_json::json;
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
fn expected_position_paused() {
    let p = playback(5000, 1000, Stage::Paused, 1.0);
    assert_eq!(p.expected_position_ms(9000), 5000);
}

#[test]
fn expected_position_playing() {
    assert_eq!(playback(5000, 1000, Stage::Playing, 1.0).expected_position_ms(3500), 7500);
    assert_eq!(playback(5000, 1000, Stage::Playing, 1.5).expected_position_ms(3500), 8750);
}

#[test]
fn expected_position_waiting_freezes() {
    let wait = Wait {
        reason: WaitReason::ItemStart,
        waiting_for: vec![ParticipantId(2)],
        then_play: true,
    };
    let p = playback(5000, 1000, Stage::Waiting(wait), 1.0);
    assert!(!p.is_playing() && p.wants_to_play());
    assert_eq!(p.expected_position_ms(9000), 5000);
}

#[test]
fn expected_position_now_before_at() {
    let p = playback(5000, 1000, Stage::Playing, 1.0);
    assert_eq!(p.expected_position_ms(500), 5000);
}

#[test]
fn player_report_json_shape() {
    let v = serde_json::to_value(PlayerReport::Failed { message: "x".into() }).unwrap();
    assert_eq!(v, json!({"kind": "Failed", "message": "x"}));
}

#[test]
fn ids_are_transparent() {
    assert_eq!(serde_json::to_value(ParticipantId(7)).unwrap(), json!(7));
    assert_eq!(serde_json::to_value(FileId("ab".into())).unwrap(), json!("ab"));
}

#[test]
fn unit_enums_are_strings() {
    assert_eq!(serde_json::to_value(ControlMode::HostOnly).unwrap(), json!("HostOnly"));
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

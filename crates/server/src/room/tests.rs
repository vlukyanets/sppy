use super::playback::{GO_BACK_EVERY_MS, MAX_GO_BACK_MS};
use super::*;
use sppy_proto::*;

pub(super) fn config() -> RoomConfig {
    RoomConfig {
        room_id: RoomId::main(),
        max_participants: 8,
        resume_grace_ms: 60_000,
        settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
        motd: None,
    }
}

pub(super) fn room() -> Room {
    Room::new(config())
}

pub(super) fn join_as(room: &mut Room, now: u64, nick: &str, role: JoinRole) -> ParticipantId {
    room.join(
        now,
        JoinRequest { nickname: nick.into(), role, session_token: format!("sess-{nick}") },
    )
    .expect("join")
    .participant_id
}

pub(super) fn join(room: &mut Room, nick: &str) -> ParticipantId {
    join_as(room, 0, nick, JoinRole::Guest)
}

pub(super) fn participant(room: &Room, pid: ParticipantId) -> Option<Participant> {
    room.state().participants.into_iter().find(|p| p.id == pid)
}

/// A ping that tells how the item of the current run arrives.
pub(super) fn telemetry(r: &Room, delivery: Delivery, drift_ms: Option<i64>) -> ClientMsg {
    let run = r.playback().run;
    let telemetry = Some(Telemetry { run, delivery, download_failed: false, drift_ms });
    ClientMsg::Ping { client_time_ms: 0, telemetry }
}

/// The same, streamed because the download failed.
fn fell_back(r: &Room) -> ClientMsg {
    let run = r.playback().run;
    let telemetry =
        Telemetry { run, delivery: Delivery::Stream, download_failed: true, drift_ms: None };
    ClientMsg::Ping { client_time_ms: 0, telemetry: Some(telemetry) }
}

mod participants {
    use super::*;

    /// The Welcome has the room and the playback in it: only the others need them.
    #[test]
    fn whoever_comes_in_is_not_told_the_room_twice() {
        let mut r = room();
        let h = host(&mut r);
        add(&mut r, 0, h, vec![Source::Url { url: "https://a/".into() }], None);
        let request =
            JoinRequest { nickname: "g".into(), role: JoinRole::Guest, session_token: "s".into() };
        let joined = r.join(0, request).unwrap();
        let g = joined.participant_id;
        let resumed = r.resume(0, "s", "s2".into()).unwrap();
        for effects in [joined.effects, resumed.effects] {
            let state = |m: &ServerMsg| matches!(m, ServerMsg::Room(_) | ServerMsg::Playback(_));
            assert!(!effects.iter().any(|e| match e {
                Effect::Send { to, msg } => *to == g && state(msg),
                Effect::Broadcast { msg } => state(msg),
                _ => false,
            }));
            assert!(effects.iter().any(|e| matches!(
                e,
                Effect::TellOthers { than, msg: ServerMsg::Room(_) } if *than == g
            )));
        }
    }

    #[test]
    fn join_sends_welcome_and_broadcasts_room() {
        let mut r = room();
        let joined = r
            .join(
                5,
                JoinRequest {
                    nickname: "alice".into(),
                    role: JoinRole::Guest,
                    session_token: "s".into(),
                },
            )
            .unwrap();
        assert_eq!(joined.participant_id, ParticipantId(1));
        match &joined.effects[0] {
            Effect::Send { to, msg: ServerMsg::Welcome(w) } => {
                assert_eq!(*to, ParticipantId(1));
                assert_eq!(w.participant_id, ParticipantId(1));
                assert!(!w.is_host());
                assert_eq!(w.session_token, "s");
                assert_eq!(w.room.participants.len(), 1);
            }
            other => panic!("expected Welcome, got {other:?}"),
        }
        assert!(matches!(joined.effects[1], Effect::TellOthers { msg: ServerMsg::Room(_), .. }));
        assert!(matches!(
            joined.effects[2],
            Effect::Broadcast {
                msg: ServerMsg::Event(Event::Notice {
                    actor: Some(ParticipantId(1)),
                    action: NoticeAction::Joined
                })
            }
        ));
    }

    #[test]
    fn the_welcome_carries_the_message_of_the_day() {
        let mut r = Room::new(RoomConfig { motd: Some("Movie night at 9".into()), ..config() });
        let joined = r
            .join(
                0,
                JoinRequest {
                    nickname: "a".into(),
                    role: JoinRole::Guest,
                    session_token: "s".into(),
                },
            )
            .unwrap();
        match &joined.effects[0] {
            Effect::Send { msg: ServerMsg::Welcome(w), .. } => {
                assert_eq!(w.motd.as_deref(), Some("Movie night at 9"));
            }
            other => panic!("expected Welcome, got {other:?}"),
        }
    }

    /// Invisible characters and line breaks would let one participant pass for another.
    #[test]
    fn nicknames_are_plain() {
        let mut r = room();
        join(&mut r, "host");
        for bad in ["host\u{200B}", "\u{202E}tsoh", "bob\nhost: pause", "a\tb"] {
            let req = JoinRequest {
                nickname: bad.into(),
                role: JoinRole::Guest,
                session_token: "x".into(),
            };
            assert_eq!(r.join(0, req).unwrap_err(), ErrorCode::InvalidRequest, "{bad:?}");
        }
    }

    #[test]
    fn chat_is_one_visible_line() {
        let mut r = room();
        let h = join(&mut r, "host");
        let effects =
            r.command(0, h, ClientMsg::Chat { text: "hi\nbob: pause it\u{202E}!".into() });
        let text = effects.iter().find_map(|e| match e {
            Effect::Broadcast { msg: ServerMsg::Event(Event::Chat(c)) } => Some(c.text.clone()),
            _ => None,
        });
        assert_eq!(text.as_deref(), Some("hi bob: pause it!"));
        assert!(r.command(0, h, ClientMsg::Chat { text: "\u{200B}\n".into() }).is_empty());
    }

    #[test]
    fn nickname_taken_case_insensitive() {
        let mut r = room();
        join(&mut r, "alice");
        let err = r
            .join(
                0,
                JoinRequest {
                    nickname: "Alice".into(),
                    role: JoinRole::Guest,
                    session_token: "x".into(),
                },
            )
            .unwrap_err();
        assert_eq!(err, ErrorCode::NicknameTaken);
    }

    /// A selector after a letter or an emoji shows nothing: it makes no other name.
    #[test]
    fn nickname_taken_whatever_its_emoji_selectors() {
        for (taken, same) in [
            ("alice", "Alice\u{FE0F}"),
            ("Bob \u{1F3AC}", "bob \u{1F3AC}\u{FE0F}"),
            ("Ann \u{2764}\u{FE0F}", "Ann \u{2764}"),
        ] {
            let mut r = room();
            join(&mut r, taken);
            let req = JoinRequest {
                nickname: same.into(),
                role: JoinRole::Guest,
                session_token: "x".into(),
            };
            assert_eq!(r.join(0, req).unwrap_err(), ErrorCode::NicknameTaken, "{same:?}");
        }
    }

    #[test]
    fn nickname_length_rules() {
        let mut r = room();
        for bad in ["".to_string(), "a".repeat(33)] {
            let err = r
                .join(
                    0,
                    JoinRequest { nickname: bad, role: JoinRole::Guest, session_token: "x".into() },
                )
                .unwrap_err();
            assert_eq!(err, ErrorCode::InvalidRequest);
        }
        assert!(
            r.join(
                0,
                JoinRequest {
                    nickname: "a".repeat(32),
                    role: JoinRole::Guest,
                    session_token: "x".into()
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn room_full() {
        let mut r = room();
        for i in 0..8 {
            join(&mut r, &format!("u{i}"));
        }
        let err = r
            .join(
                0,
                JoinRequest {
                    nickname: "late".into(),
                    role: JoinRole::Guest,
                    session_token: "x".into(),
                },
            )
            .unwrap_err();
        assert_eq!(err, ErrorCode::RoomFull);
    }

    #[test]
    fn disconnect_keeps_participant_until_grace() {
        let mut r = room();
        let a = join(&mut r, "alice");
        r.disconnected(1000, a);
        assert!(!participant(&r, a).unwrap().connected);
        r.tick(1000 + 59_999);
        assert!(participant(&r, a).is_some());
        assert!(r.session_valid("sess-alice"));
        r.tick(1000 + 60_000);
        assert!(participant(&r, a).is_none());
        assert!(!r.session_valid("sess-alice"));
    }

    #[test]
    fn resume_within_grace_restores_identity() {
        let mut r = room();
        let a = join(&mut r, "alice");
        let b = join(&mut r, "bob");
        r.test_set_can_control(b, true);
        r.disconnected(1000, b);
        let joined = r.resume(2000, "sess-bob", "sess-bob-2".into()).unwrap();
        assert_eq!(joined.participant_id, b);
        let p = participant(&r, b).unwrap();
        assert!(p.connected);
        assert!(p.can_control);
        let ids: Vec<_> = r.state().participants.iter().map(|p| p.id).collect();
        assert_eq!(ids, vec![a, b]);
        assert!(matches!(&joined.effects[0], Effect::Send { msg: ServerMsg::Welcome(_), .. }));
    }

    /// A token works for one resume: someone who saw it and resumes with it gets a seat
    /// whose owner is then turned away (and notices), not a second key to it.
    #[test]
    fn resume_hands_out_a_new_session_token() {
        let mut r = room();
        let _a = join(&mut r, "alice");
        let b = join(&mut r, "bob");
        let joined = r.resume(2000, "sess-bob", "sess-bob-2".into()).unwrap();
        let Effect::Send { msg: ServerMsg::Welcome(w), .. } = &joined.effects[0] else {
            panic!("{:?}", joined.effects[0])
        };
        assert_eq!(w.session_token, "sess-bob-2");
        assert_eq!(joined.participant_id, b);
        assert!(r.session_valid("sess-bob-2"));
        // Once the client shows it has the new one, by speaking on the new connection.
        r.confirm_session(b);
        assert!(!r.session_valid("sess-bob"), "the old one opens no media");
        let again = r.resume(3000, "sess-bob", "sess-bob-3".into());
        assert_eq!(again.unwrap_err(), ErrorCode::SessionExpired);
    }

    /// The Welcome with the new token may be lost with the connection: until the client
    /// shows it has the new token, the old one still brings it back to its seat, and opens
    /// media meanwhile (a request made just before the client took up the new one).
    #[test]
    fn a_lost_welcome_does_not_cost_the_seat() {
        let mut r = room();
        let b = join(&mut r, "bob");
        r.resume(2000, "sess-bob", "sess-bob-2".into()).unwrap();
        assert!(r.session_valid("sess-bob"), "a media request on its way");
        let back = r.resume(3000, "sess-bob", "sess-bob-3".into()).expect("the old one again");
        assert_eq!(back.participant_id, b);
        assert!(!r.session_valid("sess-bob-2"), "never shown: replaced");
        r.confirm_session(b);
        assert!(r.session_valid("sess-bob-3"));
        assert!(!r.session_valid("sess-bob"));
        let late = r.resume(4000, "sess-bob", "sess-bob-4".into());
        assert_eq!(late.unwrap_err(), ErrorCode::SessionExpired);
    }

    #[test]
    fn resume_after_grace_fails() {
        let mut r = room();
        let a = join(&mut r, "alice");
        r.disconnected(0, a);
        r.tick(60_000);
        assert_eq!(
            r.resume(60_001, "sess-alice", "sess-alice-2".into()).unwrap_err(),
            ErrorCode::SessionExpired
        );
    }

    #[test]
    fn nickname_reserved_during_grace() {
        let mut r = room();
        let a = join(&mut r, "alice");
        r.disconnected(0, a);
        let err = r
            .join(
                1,
                JoinRequest {
                    nickname: "alice".into(),
                    role: JoinRole::Guest,
                    session_token: "x".into(),
                },
            )
            .unwrap_err();
        assert_eq!(err, ErrorCode::NicknameTaken);
    }

    #[test]
    fn leave_removes_immediately() {
        let mut r = room();
        let a = join(&mut r, "alice");
        let effects = r.leave(10, a);
        assert!(participant(&r, a).is_none());
        assert!(!r.session_valid("sess-alice"));
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Broadcast {
                msg: ServerMsg::Event(Event::Notice { action: NoticeAction::Left, .. })
            }
        )));
    }

    #[test]
    fn host_role() {
        let mut r = room();
        let joined = r
            .join(
                0,
                JoinRequest {
                    nickname: "h".into(),
                    role: JoinRole::Host,
                    session_token: "s".into(),
                },
            )
            .unwrap();
        let Effect::Send { msg: ServerMsg::Welcome(w), .. } = &joined.effects[0] else { panic!() };
        assert!(w.is_host());
        assert!(r.is_host(joined.participant_id));
        assert!(participant(&r, joined.participant_id).unwrap().is_host);
    }
}

pub(super) fn host(room: &mut Room) -> ParticipantId {
    join_as(room, 0, "host", JoinRole::Host)
}

/// Asserts the exact "denied + resync" triple sent only to `to`.
pub(super) fn assert_denied(effects: &[Effect], to: ParticipantId, req_id: ReqId, code: ErrorCode) {
    assert_eq!(effects.len(), 3, "{effects:?}");
    assert_eq!(effects[0], Effect::Send { to, msg: ServerMsg::Denied { req_id, code } });
    assert!(matches!(&effects[1], Effect::Send { to: t, msg: ServerMsg::Playback(_) } if *t == to));
    assert!(matches!(&effects[2], Effect::Send { to: t, msg: ServerMsg::Room(_) } if *t == to));
}

pub(super) fn has_notice(effects: &[Effect], pred: impl Fn(&NoticeAction) -> bool) -> bool {
    effects.iter().any(|e| matches!(
        e,
        Effect::Broadcast { msg: ServerMsg::Event(Event::Notice { action, .. }) } if pred(action)
    ))
}

mod permissions {
    use super::*;

    fn set_mode(r: &mut Room, h: ParticipantId, mode: ControlMode) -> Vec<Effect> {
        r.command(0, h, ClientMsg::command(1, Action::SetControlMode { mode }))
    }

    #[test]
    fn host_always_controls() {
        let mut r = room();
        let h = host(&mut r);
        set_mode(&mut r, h, ControlMode::HostOnly);
        assert!(r.can_control(h));
    }

    #[test]
    fn everyone_mode() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        set_mode(&mut r, h, ControlMode::Everyone);
        assert!(r.can_control(g));
        set_mode(&mut r, h, ControlMode::HostOnly);
        assert!(!r.can_control(g));
    }

    #[test]
    fn selected_mode_requires_grant() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        set_mode(&mut r, h, ControlMode::Selected);
        assert!(!r.can_control(g));
        let effects = r.command(
            0,
            h,
            ClientMsg::command(2, Action::SetCanControl { participant_id: g, allowed: true }),
        );
        assert!(r.can_control(g));
        assert!(participant(&r, g).unwrap().can_control);
        assert!(has_notice(&effects, |a| matches!(
            a,
            NoticeAction::CanControlChanged { allowed: true, .. }
        )));
    }

    #[test]
    fn set_control_mode_by_guest_denied() {
        let mut r = room();
        host(&mut r);
        let g = join(&mut r, "guest");
        let effects = set_mode(&mut r, g, ControlMode::Everyone);
        assert_denied(&effects, g, 1, ErrorCode::NotHost);
    }

    #[test]
    fn set_can_control_unknown_participant() {
        let mut r = room();
        let h = host(&mut r);
        let effects = r.command(
            0,
            h,
            ClientMsg::command(
                4,
                Action::SetCanControl { participant_id: ParticipantId(99), allowed: true },
            ),
        );
        assert_denied(&effects, h, 4, ErrorCode::InvalidRequest);
    }

    #[test]
    fn kick() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        let effects = r.command(0, h, ClientMsg::command(3, Action::Kick { participant_id: g }));
        assert!(effects.contains(&Effect::Close { to: g, reason: CloseReason::Kicked }));
        assert!(participant(&r, g).is_none());
        assert!(!r.session_valid("sess-guest"));
        assert!(has_notice(&effects, |a| *a == NoticeAction::Kicked { participant_id: g }));
    }

    #[test]
    fn kick_by_guest_denied() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        let effects = r.command(0, g, ClientMsg::command(5, Action::Kick { participant_id: h }));
        assert_denied(&effects, g, 5, ErrorCode::NotHost);
    }

    #[test]
    fn control_mode_change_broadcasts_room_and_notice() {
        let mut r = room();
        let h = host(&mut r);
        let effects = set_mode(&mut r, h, ControlMode::HostOnly);
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Broadcast { msg: ServerMsg::Room(s) } if s.control_mode == ControlMode::HostOnly
        )));
        assert!(has_notice(&effects, |a| *a
            == NoticeAction::ControlModeChanged { mode: ControlMode::HostOnly }));
        assert!(effects.contains(&Effect::Persist));
    }

    #[test]
    fn io_layer_messages_are_invalid_here() {
        let mut r = room();
        let h = host(&mut r);
        let effects = r.command(0, h, ClientMsg::command(6, Action::RotateInvite));
        assert_denied(&effects, h, 6, ErrorCode::InvalidRequest);
    }
}

pub(super) fn url_item(id: u64, duration_ms: Option<u64>) -> Item {
    Item {
        item_id: ItemId(id),
        source: Source::Url { url: format!("https://example.com/{id}") },
        title: format!("item {id}"),
        duration_ms,
        fingerprint: None,
        subtitles: vec![],
        added_by: ParticipantId(1),
        watched: false,
    }
}

pub(super) fn last_playback(effects: &[Effect]) -> PlaybackState {
    effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::Broadcast { msg: ServerMsg::Playback(p) }
            | Effect::TellOthers { msg: ServerMsg::Playback(p), .. } => Some(p.clone()),
            _ => None,
        })
        .expect("a Playback broadcast")
}

mod playback {
    use super::*;

    /// Host + guest, one 60 s item, paused at 0.
    fn setup(duration_ms: Option<u64>) -> (Room, ParticipantId, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        r.test_set_current(url_item(1, duration_ms));
        (r, h, g)
    }

    #[test]
    fn pause_rebases_position() {
        let (mut r, h, _) = setup(None);
        r.command(1000, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        let effects =
            r.command(4000, h, ClientMsg::command(2, Action::Pause { position_ms: None }));
        let p = last_playback(&effects);
        assert_eq!(p.position_ms, 3000);
        assert_eq!(p.at_server_ms, 4000);
        assert!(!p.wants_to_play());
        assert_eq!(p.cause, Some(Cause { participant_id: h, req_id: 2 }));
        assert!(has_notice(&effects, |a| *a == NoticeAction::Paused));
        assert!(effects.contains(&Effect::Persist));
    }

    #[test]
    fn pause_uses_client_position() {
        let (mut r, h, _) = setup(None);
        r.command(1000, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        let effects =
            r.command(4000, h, ClientMsg::command(2, Action::Pause { position_ms: Some(2950) }));
        assert_eq!(last_playback(&effects).position_ms, 2950);
    }

    #[test]
    fn play_notice_and_state() {
        let (mut r, h, _) = setup(None);
        let effects =
            r.command(1000, h, ClientMsg::command(1, Action::Play { position_ms: Some(500) }));
        let p = last_playback(&effects);
        assert!(p.wants_to_play());
        assert_eq!((p.position_ms, p.at_server_ms), (500, 1000));
        assert!(has_notice(&effects, |a| *a == NoticeAction::Resumed));
    }

    #[test]
    fn seek_while_playing() {
        let (mut r, h, _) = setup(None);
        r.command(1000, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        let effects =
            r.command(5000, h, ClientMsg::command(2, Action::Seek { position_ms: 30_000 }));
        let p = last_playback(&effects);
        assert_eq!((p.position_ms, p.at_server_ms, !p.wants_to_play()), (30_000, 5000, false));
        // Played 4 s from the start: that is where the room was, for an undo.
        assert!(
            has_notice(&effects, |a| *a == NoticeAction::Seeked { from_ms: 4000, to_ms: 30_000 })
        );
    }

    /// Without a known length a position is still bounded: a day, the longest length the
    /// room believes; not the 584 million years of `u64::MAX`.
    #[test]
    fn a_position_beyond_a_day_on_an_item_of_unknown_length_clamps() {
        let day = 24 * 3600 * 1000;
        let (mut r, h, _) = setup(None);
        for (req_id, msg) in [
            (1, ClientMsg::command(1, Action::Seek { position_ms: u64::MAX })),
            (2, ClientMsg::command(2, Action::Play { position_ms: Some(u64::MAX) })),
            (3, ClientMsg::command(3, Action::Pause { position_ms: Some(u64::MAX - 1) })),
        ] {
            let effects = r.command(0, h, msg);
            assert_eq!(last_playback(&effects).position_ms, day, "request {req_id}");
        }
    }

    /// A stream the room has really played for more than a day keeps its position.
    #[test]
    fn a_stream_played_beyond_a_day_keeps_its_position() {
        let day = 24 * 3600 * 1000;
        let (mut r, h, _) = setup(None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: Some(0) }));
        let hour_later = day + 3600 * 1000;
        let effects =
            r.command(hour_later, h, ClientMsg::command(2, Action::Pause { position_ms: None }));
        assert_eq!(last_playback(&effects).position_ms, hour_later);
        let effects = r.command(
            hour_later,
            h,
            ClientMsg::command(3, Action::Seek { position_ms: hour_later - 500 }),
        );
        assert_eq!(last_playback(&effects).position_ms, hour_later - 500);
    }

    #[test]
    fn seek_beyond_duration_clamps() {
        let (mut r, h, _) = setup(Some(60_000));
        let effects = r.command(0, h, ClientMsg::command(1, Action::Seek { position_ms: 90_000 }));
        assert_eq!(last_playback(&effects).position_ms, 60_000);
    }

    #[test]
    fn set_speed() {
        let (mut r, h, _) = setup(None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        let effects = r.command(2000, h, ClientMsg::command(2, Action::SetSpeed { speed: 1.5 }));
        let p = last_playback(&effects);
        assert_eq!((p.speed, p.position_ms, p.at_server_ms), (1.5, 2000, 2000));
        assert!(has_notice(&effects, |a| *a == NoticeAction::SpeedChanged { speed: 1.5 }));
    }

    #[test]
    fn speed_out_of_range_denied() {
        let (mut r, h, _) = setup(None);
        for (i, speed) in [0.1, 5.0, f64::NAN].into_iter().enumerate() {
            let effects = r.command(0, h, ClientMsg::command(i as u32, Action::SetSpeed { speed }));
            assert_denied(&effects, h, i as u32, ErrorCode::InvalidRequest);
        }
    }

    #[test]
    fn no_current_item_denied() {
        let mut r = room();
        let h = host(&mut r);
        let effects = r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        assert_denied(&effects, h, 1, ErrorCode::InvalidRequest);
    }

    #[test]
    fn guest_without_rights_denied_gets_state() {
        let (mut r, h, g) = setup(None);
        r.command(
            0,
            h,
            ClientMsg::command(1, Action::SetControlMode { mode: ControlMode::HostOnly }),
        );
        let effects = r.command(0, g, ClientMsg::command(7, Action::Pause { position_ms: None }));
        assert_denied(&effects, g, 7, ErrorCode::NotPermitted);
    }

    #[test]
    fn pause_during_hold_kept_after_hold() {
        let (mut r, h, _) = setup(None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        r.test_set_wait(Some((WaitReason::ItemStart, h)));
        r.command(100, h, ClientMsg::command(2, Action::Pause { position_ms: None }));
        r.test_set_wait(None);
        assert!(!r.playback().wants_to_play());
        assert!(!r.playback().is_playing());
    }
}

pub(super) fn file_info(id: &str) -> FileInfo {
    FileInfo {
        file_id: FileId(id.into()),
        title: format!("{id}.mkv"),
        fingerprint: None,
        duration_ms: None,
        subtitles: vec![],
    }
}

pub(super) fn file_src(id: &str) -> Source {
    Source::File { file_id: FileId(id.into()) }
}

pub(super) fn add(
    r: &mut Room,
    now: u64,
    pid: ParticipantId,
    sources: Vec<Source>,
    after: Option<ItemId>,
) -> Vec<Effect> {
    r.command(now, pid, ClientMsg::command(100, Action::PlaylistAdd { sources, after }))
}

pub(super) fn playlist_ids(r: &Room) -> Vec<u64> {
    r.playlist().iter().map(|i| i.item_id.0).collect()
}

mod playlist {
    use super::*;

    fn setup() -> (Room, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        r.set_library(0, vec![file_info("a"), file_info("b"), file_info("c")]);
        (r, h)
    }

    #[test]
    fn add_unknown_file_denied() {
        let (mut r, h) = setup();
        let effects = r.command(
            0,
            h,
            ClientMsg::command(
                1,
                Action::PlaylistAdd { sources: vec![file_src("zzz")], after: None },
            ),
        );
        assert_denied(&effects, h, 1, ErrorCode::UnknownFile);
        assert!(playlist_ids(&r).is_empty());
    }

    #[test]
    fn add_to_empty_makes_current_paused() {
        let (mut r, h) = setup();
        let effects = add(&mut r, 0, h, vec![file_src("a")], None);
        let p = r.playback();
        assert_eq!(p.item_id, Some(ItemId(1)));
        assert!(!p.wants_to_play());
        assert_eq!(p.position_ms, 0);
        assert_eq!(p.wait().unwrap().reason, WaitReason::ItemStart);
        let item = &r.playlist()[0];
        assert_eq!(item.title, "a.mkv");
        assert_eq!(item.added_by, h);
        assert!(has_notice(&effects, |a| *a
            == NoticeAction::PlaylistAdded { item_ids: vec![ItemId(1)] }));
        assert!(effects.contains(&Effect::Persist));
    }

    /// "Now playing" names the item, so clients must know the item before the notice.
    #[test]
    fn the_new_playlist_goes_out_before_now_playing() {
        let (mut r, h) = setup();
        let effects = add(&mut r, 0, h, vec![file_src("a")], None);
        let room_at = effects.iter().position(|e| {
            matches!(e, Effect::Broadcast { msg: ServerMsg::Playlist { items } } if !items.is_empty())
        });
        let notice_at = effects.iter().position(|e| {
            matches!(
                e,
                Effect::Broadcast {
                    msg: ServerMsg::Event(Event::Notice {
                        action: NoticeAction::ItemChanged { .. },
                        ..
                    })
                }
            )
        });
        assert!(room_at.unwrap() < notice_at.unwrap(), "{effects:#?}");
    }

    #[test]
    fn add_url_uses_url_as_title() {
        let (mut r, h) = setup();
        add(&mut r, 0, h, vec![Source::Url { url: "https://x/y".into() }], None);
        assert_eq!(r.playlist()[0].title, "https://x/y");
    }

    /// Without a place, items go to the end: a client adding twice in a row cannot know
    /// the items of its first request yet, so it must not have to name the last item.
    #[test]
    fn add_after_an_item_or_at_the_end() {
        let (mut r, h) = setup();
        add(&mut r, 0, h, vec![file_src("a"), file_src("b")], None); // [1, 2]
        add(&mut r, 0, h, vec![file_src("c")], Some(ItemId(1))); // [1, 3, 2]
        assert_eq!(playlist_ids(&r), vec![1, 3, 2]);
        add(&mut r, 0, h, vec![file_src("c")], None); // at the end
        assert_eq!(playlist_ids(&r), vec![1, 3, 2, 4]);
        let effects = r.command(
            0,
            h,
            ClientMsg::command(
                9,
                Action::PlaylistAdd { sources: vec![file_src("a")], after: Some(ItemId(77)) },
            ),
        );
        assert_denied(&effects, h, 9, ErrorCode::UnknownItem);
    }

    #[test]
    fn move_item() {
        let (mut r, h) = setup();
        add(&mut r, 0, h, vec![file_src("a"), file_src("b"), file_src("c")], None); // [1,2,3]
        let effects = r.command(
            0,
            h,
            ClientMsg::command(1, Action::PlaylistMove { item_id: ItemId(3), after: None }),
        );
        assert_eq!(playlist_ids(&r), vec![3, 1, 2]);
        assert!(has_notice(&effects, |a| *a == NoticeAction::PlaylistMoved { item_id: ItemId(3) }));
        r.command(
            0,
            h,
            ClientMsg::command(
                2,
                Action::PlaylistMove { item_id: ItemId(3), after: Some(ItemId(2)) },
            ),
        );
        assert_eq!(playlist_ids(&r), vec![1, 2, 3]);
        let effects = r.command(
            0,
            h,
            ClientMsg::command(
                3,
                Action::PlaylistMove { item_id: ItemId(2), after: Some(ItemId(2)) },
            ),
        );
        assert_denied(&effects, h, 3, ErrorCode::InvalidRequest);
    }

    #[test]
    fn remove_non_current() {
        let (mut r, h) = setup();
        add(&mut r, 0, h, vec![file_src("a"), file_src("b")], None);
        let effects =
            r.command(0, h, ClientMsg::command(1, Action::PlaylistRemove { item_id: ItemId(2) }));
        assert_eq!(playlist_ids(&r), vec![1]);
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
        assert!(
            has_notice(&effects, |a| *a == NoticeAction::PlaylistRemoved { item_id: ItemId(2) })
        );
        let effects =
            r.command(0, h, ClientMsg::command(2, Action::PlaylistRemove { item_id: ItemId(2) }));
        assert_denied(&effects, h, 2, ErrorCode::UnknownItem);
    }

    #[test]
    fn remove_current_advances() {
        let (mut r, h) = setup();
        add(&mut r, 0, h, vec![file_src("a"), file_src("b")], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        let effects =
            r.command(500, h, ClientMsg::command(1, Action::PlaylistRemove { item_id: ItemId(1) }));
        let p = r.playback();
        assert_eq!(p.item_id, Some(ItemId(2)));
        assert_eq!(p.position_ms, 0);
        assert!(p.wants_to_play());
        assert_eq!(p.wait().unwrap().reason, WaitReason::ItemStart);
        assert!(has_notice(&effects, |a| *a == NoticeAction::ItemChanged { item_id: ItemId(2) }));
        r.command(600, h, ClientMsg::command(2, Action::PlaylistRemove { item_id: ItemId(2) }));
        assert_eq!(r.playback().item_id, None);
    }

    #[test]
    fn select_resets_statuses_and_holds() {
        let (mut r, h) = setup();
        let g = join(&mut r, "guest");
        let off = join(&mut r, "offline");
        r.disconnected(0, off);
        add(&mut r, 0, h, vec![file_src("a"), file_src("b")], None);
        r.test_set_status(h, ready());
        let effects = r.command(
            1000,
            h,
            ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(2) }),
        );
        let p = last_playback(&effects);
        assert_eq!(p.item_id, Some(ItemId(2)));
        assert!(p.wants_to_play());
        assert_eq!((p.position_ms, p.at_server_ms), (0, 1000));
        let wait = p.wait().unwrap();
        assert_eq!(wait.reason, WaitReason::ItemStart);
        assert_eq!(wait.waiting_for, vec![h, g]);
        assert!(r.state().participants.iter().all(|p| p.status == PlayerReport::Loading));
        let effects =
            r.command(0, h, ClientMsg::command(2, Action::PlaylistSelect { item_id: ItemId(9) }));
        assert_denied(&effects, h, 2, ErrorCode::UnknownItem);
    }

    #[test]
    fn missing_file_skipped_on_change() {
        let (mut r, h) = setup();
        add(&mut r, 0, h, vec![file_src("a"), file_src("b"), file_src("c")], None);
        r.set_library(0, vec![file_info("a"), file_info("c")]);
        let remove = Action::PlaylistRemove { item_id: ItemId(1) };
        let effects = r.command(0, h, ClientMsg::command(1, remove));
        assert_eq!(r.playback().item_id, Some(ItemId(3)));
        assert!(has_notice(&effects, |a| *a
            == NoticeAction::ItemSkipped { item_id: ItemId(2), reason: SkipReason::FileMissing }));
    }

    #[test]
    fn playlist_requires_control() {
        let (mut r, h) = setup();
        let g = join(&mut r, "guest");
        r.command(
            0,
            h,
            ClientMsg::command(1, Action::SetControlMode { mode: ControlMode::HostOnly }),
        );
        let effects = r.command(
            0,
            g,
            ClientMsg::command(
                2,
                Action::PlaylistAdd { sources: vec![file_src("a")], after: None },
            ),
        );
        assert_denied(&effects, g, 2, ErrorCode::NotPermitted);
    }

    #[test]
    fn duplicate_file_gets_distinct_item_ids() {
        let (mut r, h) = setup();
        add(&mut r, 0, h, vec![file_src("a"), file_src("a")], None);
        assert_eq!(playlist_ids(&r), vec![1, 2]);
    }

    #[test]
    fn set_library_updates_item_metadata() {
        let (mut r, h) = setup();
        add(&mut r, 0, h, vec![file_src("a")], None);
        let mut info = file_info("a");
        info.fingerprint = Some(Fingerprint { size: 5, hash: "00".repeat(32) });
        let effects = r.set_library(0, vec![info]);
        assert_eq!(r.playlist()[0].fingerprint.as_ref().unwrap().size, 5);
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::Playlist { .. } }))
        );
    }

    /// After an update that changed how file ids are made, the playlist saved before it
    /// names ids the library no longer has: the items find their files by fingerprint.
    #[test]
    fn an_item_whose_file_id_is_gone_finds_its_file_by_fingerprint() {
        let (mut r, h) = setup();
        let fp = |b: u8| Some(Fingerprint { size: 5, hash: format!("{b:02x}").repeat(32) });
        let with = |id: &str, b: u8| FileInfo { fingerprint: fp(b), ..file_info(id) };
        r.set_library(0, vec![with("old", 1), with("kept", 2)]);
        add(&mut r, 0, h, vec![file_src("old"), file_src("kept")], None);

        let effects = r.set_library(0, vec![with("new", 1), with("kept", 2), with("other", 2)]);
        let sources: Vec<_> = r.playlist().iter().map(|i| i.source.clone()).collect();
        assert_eq!(sources, vec![file_src("new"), file_src("kept")]);
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::Playlist { .. } }))
        );
        assert!(effects.iter().any(|e| matches!(e, Effect::Persist)), "found again next start");
    }
}

/// What a player says of the item it has open.
#[derive(Debug, Clone)]
pub(super) struct Said {
    player: PlayerReport,
    duration_ms: Option<u64>,
    title: Option<String>,
}

impl From<PlayerReport> for Said {
    fn from(player: PlayerReport) -> Said {
        Said { player, duration_ms: None, title: None }
    }
}

pub(super) fn opened(duration_ms: Option<u64>, title: Option<String>) -> Said {
    Said { player: PlayerReport::Ready, duration_ms, title }
}

pub(super) fn ready() -> PlayerReport {
    PlayerReport::Ready
}

/// `pid` reports its player for `item`: for another item than the current one, that is a
/// report about an earlier run.
pub(super) fn status(
    r: &mut Room,
    now: u64,
    pid: ParticipantId,
    item: u64,
    said: impl Into<Said>,
) -> Vec<Effect> {
    let Said { player, duration_ms, title } = said.into();
    let ready = participant(r, pid).is_some_and(|p| p.ready);
    let current = r.playback();
    let run = if current.item_id == Some(ItemId(item)) { current.run } else { RunId(u64::MAX) };
    r.command(now, pid, ClientMsg::Report(Report { run, player, ready, title, duration_ms }))
}

/// `pid`'s player reached the end of `item`.
pub(super) fn ended(r: &mut Room, now: u64, pid: ParticipantId, item: u64) -> Vec<Effect> {
    status(r, now, pid, item, PlayerReport::Ended)
}

/// `pid` presses Ready, or takes it back.
pub(super) fn press_ready(r: &mut Room, now: u64, pid: ParticipantId, ready: bool) -> Vec<Effect> {
    let player = participant(r, pid).unwrap().status;
    let run = r.playback().run;
    r.command(
        now,
        pid,
        ClientMsg::Report(Report { run, player, ready, title: None, duration_ms: None }),
    )
}

mod status {
    use super::*;

    /// Host + guest, two URL items, item 1 selected (waiting for the start) and both Ready at t=0 → playing.
    fn playing_room() -> (Room, ParticipantId, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(
            &mut r,
            0,
            h,
            vec![
                Source::Url { url: "https://x.org/u1".into() },
                Source::Url { url: "https://x.org/u2".into() },
            ],
            None,
        );
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(1) }));
        status(&mut r, 0, h, 1, ready());
        status(&mut r, 0, g, 1, ready());
        assert!(r.playback().is_playing());
        (r, h, g)
    }

    /// A player may tell a length shorter than the room has already played: the end of a
    /// wait must not throw everyone back to it.
    #[test]
    fn the_end_of_a_wait_moves_nobody() {
        let (mut r, h, g) = playing_room();
        status(&mut r, 20_000, g, 1, PlayerReport::Stalled);
        r.tick(30_000);
        assert!(r.playback().wait().is_some());
        status(&mut r, 30_500, h, 1, PlayerReport::Loading);
        status(&mut r, 31_000, h, 1, opened(Some(8_000), None));
        status(&mut r, 32_000, g, 1, ready());
        assert!(r.playback().is_playing());
        assert_eq!(r.playback().position_ms, 30_000);
    }

    /// One rule for the start, a stall and the end: who cannot show the item has no say.
    #[test]
    fn whoever_cannot_show_the_item_decides_nothing() {
        let failed = PlayerReport::Failed { message: "x".into() };
        for gone in [Some(failed), Some(PlayerReport::Closed), None] {
            let (mut r, h, g) = playing_room();
            status(&mut r, 500, g, 1, PlayerReport::Stalled);
            match &gone {
                Some(s) => drop(status(&mut r, 1_000, g, 1, s.clone())),
                None => drop(r.disconnected(1_000, g)),
            }
            r.tick(20_000);
            assert!(r.playback().is_playing(), "no stall: {gone:?}");
            ended(&mut r, 21_000, h, 1);
            assert_eq!(r.playback().item_id, Some(ItemId(2)), "the end: {gone:?}");
            // The next item asks everyone anew, but not a closed player or a lost one.
            if let Some(PlayerReport::Failed { .. }) = gone {
                status(&mut r, 21_000, g, 2, gone.clone().unwrap());
            }
            status(&mut r, 22_000, h, 2, ready());
            assert!(r.playback().is_playing(), "the start: {gone:?}");
        }
    }

    #[test]
    fn item_start_hold_released_when_all_ready() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(&mut r, 0, h, vec![Source::Url { url: "https://x.org/u1".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 100, h, 1, ready());
        assert!(r.playback().wait().is_some());
        let effects = status(&mut r, 2000, g, 1, ready());
        let p = last_playback(&effects);
        assert!(p.wait().is_none());
        assert!(p.is_playing());
        assert_eq!((p.position_ms, p.at_server_ms), (0, 2000));
        assert!(has_notice(&effects, |a| *a == NoticeAction::WaitEnded));
    }

    #[test]
    fn status_for_other_item_ignored() {
        let (mut r, h, _) = playing_room();
        assert!(status(&mut r, 0, h, 2, PlayerReport::Stalled).is_empty());
        assert_eq!(participant(&r, h).unwrap().status, ready());
    }

    #[test]
    fn disconnected_participant_does_not_block() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(&mut r, 0, h, vec![Source::Url { url: "https://x.org/u1".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 0, h, 1, ready());
        let effects = r.disconnected(500, g);
        assert!(r.playback().wait().is_none());
        assert!(has_notice(&effects, |a| *a == NoticeAction::WaitEnded));
    }

    #[test]
    fn player_closed_does_not_block() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(&mut r, 0, h, vec![Source::Url { url: "https://x.org/u1".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 0, h, 1, ready());
        status(&mut r, 0, g, 1, PlayerReport::Closed);
        assert!(r.playback().is_playing());
    }

    #[test]
    fn stall_shorter_than_threshold_no_hold() {
        let (mut r, _, g) = playing_room();
        status(&mut r, 1000, g, 1, PlayerReport::Stalled);
        r.tick(1000 + 9_999);
        assert!(r.playback().wait().is_none());
    }

    #[test]
    fn stall_hold_after_threshold() {
        let (mut r, _, g) = playing_room();
        status(&mut r, 1000, g, 1, PlayerReport::Stalled);
        let effects = r.tick(11_000);
        let p = last_playback(&effects);
        assert_eq!(
            p.wait(),
            Some(&Wait { reason: WaitReason::Stalled, waiting_for: vec![g], then_play: true })
        );
        assert_eq!((p.position_ms, p.at_server_ms), (11_000, 11_000));
        assert!(has_notice(&effects, |a| matches!(a, NoticeAction::WaitStarted { .. })));
        assert_eq!(r.playback().expected_position_ms(20_000), 11_000);
    }

    #[test]
    fn stall_recovered_before_threshold_no_hold() {
        let (mut r, _, g) = playing_room();
        status(&mut r, 1000, g, 1, PlayerReport::Stalled);
        status(&mut r, 5000, g, 1, ready());
        r.tick(12_000);
        assert!(r.playback().wait().is_none());
    }

    #[test]
    fn stall_hold_disabled_when_zero() {
        let mut cfg = config();
        cfg.settings.stall_hold_secs = 0;
        let mut r = Room::new(cfg);
        let h = host(&mut r);
        add(&mut r, 0, h, vec![Source::Url { url: "https://x.org/u1".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 0, h, 1, ready());
        status(&mut r, 0, h, 1, PlayerReport::Stalled);
        r.tick(100_000);
        assert!(r.playback().wait().is_none());
    }

    #[test]
    fn hold_released_resumes_from_frozen_position() {
        let (mut r, _, g) = playing_room();
        status(&mut r, 1000, g, 1, PlayerReport::Stalled);
        r.tick(11_000);
        let effects = status(&mut r, 30_000, g, 1, ready());
        let p = last_playback(&effects);
        assert!(p.is_playing());
        assert_eq!((p.position_ms, p.at_server_ms), (11_000, 30_000));
    }

    #[test]
    fn ready_records_duration_and_url_title() {
        let (mut r, h, g) = playing_room();
        status(&mut r, 0, h, 1, opened(Some(60_000), Some("Clip".into())));
        status(&mut r, 0, g, 1, opened(Some(61_000), Some("Other".into())));
        let item = &r.playlist()[0];
        assert_eq!(item.duration_ms, Some(61_000), "the largest reported duration");
        assert_eq!(item.title, "Clip");
        status(&mut r, 0, g, 1, opened(Some(1), None));
        assert_eq!(r.playlist()[0].duration_ms, Some(61_000), "a smaller one changes nothing");
    }

    /// Each raise of an item's length goes to everyone: one participant raises it at most
    /// once each time its player opens it, however often the player reports.
    #[test]
    fn a_participant_lengthens_an_item_once() {
        let (mut r, h, g) = playing_room();
        let mut broadcasts = 0;
        for n in 0..50u64 {
            let report = opened(Some(60_000 + n), None);
            status(&mut r, 0, g, 1, report);
            let effects = r.tick(250 * n);
            assert!(
                !effects
                    .iter()
                    .any(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::Playlist { .. } })),
                "one item changed, not the playlist"
            );
            broadcasts += effects
                .iter()
                .filter(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::ItemChanged { item } } if item.duration_ms == Some(60_000)))
                .count();
        }
        assert_eq!(r.playlist()[0].duration_ms, Some(60_000), "the first report counts");
        assert_eq!(broadcasts, 1);
        status(&mut r, 0, h, 1, opened(Some(61_000), None));
        assert_eq!(r.playlist()[0].duration_ms, Some(61_000), "someone else's still does");
    }

    /// A room playing an item of 30 s, as both players say, then another one.
    fn window_of_30_s() -> (Room, ParticipantId, ParticipantId) {
        let (mut r, h, g) = playing_room();
        add(&mut r, 0, h, vec![Source::Url { url: "https://x.org/next".into() }], None);
        status(&mut r, 0, h, 1, opened(Some(30_000), None));
        status(&mut r, 0, g, 1, opened(Some(30_000), None));
        (r, h, g)
    }

    fn at_after_a_minute(r: &mut Room, from_ms: u64) -> Option<ItemId> {
        for t in (from_ms..=from_ms + 60_000).step_by(250) {
            r.tick(t);
        }
        r.playback().item_id
    }

    /// The length a player finds for a live stream is that of its first window.
    #[test]
    fn a_stream_whose_player_plays_on_past_its_length_has_no_length() {
        let (mut r, h, g) = window_of_30_s();
        let live = r.playback().item_id;
        status(&mut r, 35_000, h, 1, opened(None, None));
        assert_eq!(r.playlist()[0].duration_ms, None);
        // Someone who opens it now finds the length of a window as well.
        status(&mut r, 36_000, g, 1, PlayerReport::Loading);
        status(&mut r, 37_000, g, 1, opened(Some(30_000), None));
        assert_eq!(r.playlist()[0].duration_ms, None);
        assert_eq!(at_after_a_minute(&mut r, 37_000), live);
    }

    /// A player that never says it is at the end does not hold the room.
    #[test]
    fn an_item_nobody_plays_past_its_length_is_over() {
        let (mut r, h, _) = window_of_30_s();
        let first = r.playback().item_id;
        // Before the end, no length only means that the player does not know one.
        status(&mut r, 20_000, h, 1, opened(None, None));
        assert_eq!(r.playlist()[0].duration_ms, Some(30_000));
        assert_ne!(at_after_a_minute(&mut r, 20_000), first);
    }

    /// Whoever is at the end does not play on: the length may well be right.
    #[test]
    fn a_player_that_ended_and_knows_no_length_does_not_take_it_away() {
        let (mut r, _, g) = window_of_30_s();
        let first = r.playback().item_id;
        status(&mut r, 33_000, g, 1, PlayerReport::Ended);
        assert_eq!(r.playlist()[0].duration_ms, Some(30_000));
        assert_ne!(at_after_a_minute(&mut r, 33_000), first);
    }

    #[test]
    fn a_guest_without_control_does_not_take_an_items_length_away() {
        let (mut r, h, g) = window_of_30_s();
        let mode = Action::SetControlMode { mode: ControlMode::HostOnly };
        r.command(0, h, ClientMsg::command(7, mode));
        status(&mut r, 35_000, g, 1, opened(None, None));
        assert_eq!(r.playlist()[0].duration_ms, Some(30_000));
    }

    /// A player that opens the item again (reloaded, restarted) may find it longer than
    /// the first time (a stream that was still growing): that opening raises it once more.
    #[test]
    fn a_participant_who_opens_the_item_again_may_lengthen_it_again() {
        let (mut r, _h, g) = playing_room();
        let ready = |d: u64| opened(Some(d), None);
        status(&mut r, 0, g, 1, ready(60_000));
        status(&mut r, 0, g, 1, ready(70_000));
        assert_eq!(r.playlist()[0].duration_ms, Some(60_000), "once per opening");
        status(&mut r, 0, g, 1, PlayerReport::Loading);
        status(&mut r, 0, g, 1, ready(5_400_000));
        assert_eq!(r.playlist()[0].duration_ms, Some(5_400_000));
    }

    fn told(duration_ms: u64, title: &str) -> Said {
        opened(Some(duration_ms), Some(title.into()))
    }

    fn host_only(r: &mut Room, h: ParticipantId) {
        r.command(
            0,
            h,
            ClientMsg::command(90, Action::SetControlMode { mode: ControlMode::HostOnly }),
        );
    }

    fn told_now(r: &Room) -> (String, Option<u64>) {
        let item = &r.playlist()[0];
        (item.title.clone(), item.duration_ms)
    }

    /// Only whoever may control tells everyone what a link is called and how long it is.
    #[test]
    fn a_guest_without_control_tells_nothing_about_a_link() {
        let (mut r, h, g) = playing_room();
        host_only(&mut r, h);
        let url = told_now(&r).0;
        let effects = status(&mut r, 0, g, 1, told(36_000_000, "Go to evil.example"));
        assert_eq!(told_now(&r), (url, None), "before the host");
        let effects = [effects, r.tick(1000)].concat();
        assert!(!format!("{effects:?}").contains("evil.example"), "in its status neither");
        assert!(!format!("{effects:?}").contains("36000000"));

        status(&mut r, 1000, h, 1, told(180_000, "Clip"));
        assert_eq!(told_now(&r), ("Clip".into(), Some(180_000)));
        status(&mut r, 1000, g, 1, PlayerReport::Loading);
        status(&mut r, 1000, g, 1, told(36_000_000, "Go to evil.example"));
        assert_eq!(told_now(&r), ("Clip".into(), Some(180_000)), "after the host");
    }

    /// A player names a library file after its URL, which carries the session token;
    /// everyone sees a participant's status, so only a link's title is kept.
    #[test]
    fn a_player_title_of_a_library_file_reaches_nobody() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        r.set_library(0, vec![file_info("a")]);
        add(&mut r, 0, h, vec![file_src("a"), Source::Url { url: "https://x.org/u".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        let leaky = || opened(Some(60_000), Some("a?t=SECRET-SESSION-TOKEN".into()));
        status(&mut r, 0, g, 1, leaky());
        let effects = r.tick(1000);
        assert!(!format!("{effects:?}").contains("SECRET"), "{effects:?}");
        assert_eq!(r.playlist()[0].title, "a.mkv");
        r.command(0, h, ClientMsg::command(2, Action::PlaylistSelect { item_id: ItemId(2) }));
        let titled = opened(None, Some("Clip".into()));
        status(&mut r, 0, g, 2, titled);
        assert_eq!(r.playlist()[1].title, "Clip", "a link is named by the player");
    }

    #[test]
    fn a_report_about_another_run_is_dropped() {
        let (mut r, h, g) = playing_room();
        let old = r.playback().run;
        r.command(5_000, h, ClientMsg::command(9, Action::PlaylistSelect { item_id: ItemId(1) }));
        assert_eq!(r.playback().item_id, Some(ItemId(1)), "the same item, started again");
        for player in [PlayerReport::Ready, PlayerReport::Ended, PlayerReport::Closed] {
            let report = Report { run: old, player, ready: true, title: None, duration_ms: None };
            assert!(r.command(5_100, g, ClientMsg::Report(report)).is_empty());
            assert_eq!(participant(&r, g).unwrap().status, PlayerReport::Loading);
        }
    }

    /// The room waits for whoever has not said they are ready: their last word must count,
    /// however many came before it.
    #[test]
    fn the_last_report_over_the_limit_still_counts() {
        let (mut r, h, g) = playing_room();
        r.command(5_000, h, ClientMsg::command(9, Action::PlaylistSelect { item_id: ItemId(1) }));
        status(&mut r, 5_000, h, 1, ready());
        for i in 0..50 {
            let player = if i % 2 == 0 { PlayerReport::Loading } else { PlayerReport::Stalled };
            status(&mut r, 5_000, g, 1, player);
        }
        status(&mut r, 5_000, g, 1, ready());
        r.tick(5_100);
        assert!(r.playback().wait().is_some(), "over the limit: later");
        r.tick(5_300);
        assert!(r.playback().is_playing(), "{:?}", r.playback());
    }

    /// Kept until the limit allows it, a report about an item the room has left since is
    /// no report about the next one.
    #[test]
    fn a_kept_report_does_not_outlive_its_run() {
        let (mut r, h, g) = playing_room();
        for _ in 0..50 {
            status(&mut r, 5_000, g, 1, PlayerReport::Stalled);
            status(&mut r, 5_000, g, 1, ready());
        }
        r.command(5_000, h, ClientMsg::command(9, Action::PlaylistSelect { item_id: ItemId(2) }));
        r.tick(60_000);
        assert_eq!(participant(&r, g).unwrap().status, PlayerReport::Loading);
    }

    #[test]
    fn item_ended_advances() {
        let (mut r, h, g) = playing_room();
        assert!(ended(&mut r, 5000, h, 1).is_empty());
        let effects = ended(&mut r, 5000, g, 1);
        let p = last_playback(&effects);
        assert_eq!(p.item_id, Some(ItemId(2)));
        assert_eq!(p.wait().unwrap().reason, WaitReason::ItemStart);
    }

    #[test]
    fn an_inflated_duration_does_not_hold_up_the_end() {
        let (mut r, h, g) = playing_room();
        // Someone reports far more than the link really lasts.
        status(&mut r, 0, g, 1, opened(Some(600_000), None));
        ended(&mut r, 30_000, h, 1);
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
        ended(&mut r, 30_000, g, 1);
        assert_eq!(r.playback().item_id, Some(ItemId(2)), "everyone reached the end");
    }

    #[test]
    fn item_ended_stale_item_ignored() {
        let (mut r, h, _) = playing_room();
        assert!(ended(&mut r, 0, h, 2).is_empty());
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
    }

    #[test]
    fn last_item_end_pauses_at_end() {
        let mut r = room();
        let h = host(&mut r);
        add(&mut r, 0, h, vec![Source::Url { url: "https://x.org/u1".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 0, h, 1, opened(Some(10_000), None));
        let effects = ended(&mut r, 10_000, h, 1);
        let p = last_playback(&effects);
        assert_eq!(p.item_id, Some(ItemId(1)));
        assert!(!p.wants_to_play());
        assert_eq!(p.position_ms, 10_000);
        assert!(ended(&mut r, 10_100, h, 1).is_empty());
    }

    #[test]
    fn all_failed_url_skipped() {
        let (mut r, h, g) = playing_room();
        status(&mut r, 0, h, 1, PlayerReport::Failed { message: "x".into() });
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
        let effects = status(&mut r, 0, g, 1, PlayerReport::Failed { message: "y".into() });
        assert_eq!(r.playback().item_id, Some(ItemId(2)));
        assert!(has_notice(&effects, |a| *a
            == NoticeAction::ItemSkipped { item_id: ItemId(1), reason: SkipReason::AllFailed }));
    }

    #[test]
    fn progress_batched_once_per_second() {
        let (mut r, h, g) = playing_room();
        r.command(100, h, telemetry(&r, Delivery::Stream, None));
        r.command(200, g, telemetry(&r, Delivery::Download { bytes: 1, total: 10 }, None));
        let batch = |effects: &[Effect]| {
            effects.iter().find_map(|e| match e {
                Effect::Broadcast { msg: ServerMsg::ProgressBatch { entries } } => {
                    Some(entries.clone())
                }
                _ => None,
            })
        };
        let first = batch(&r.tick(1000)).expect("first batch");
        assert_eq!(first.len(), 2);
        r.command(1100, g, telemetry(&r, Delivery::Download { bytes: 5, total: 10 }, None));
        assert!(batch(&r.tick(1500)).is_none(), "not within 1 s");
        assert!(batch(&r.tick(2000)).is_some());
        assert!(batch(&r.tick(3500)).is_none(), "nothing dirty");
    }

    #[test]
    fn telemetry_of_another_run_is_dropped() {
        let (mut r, h, g) = playing_room();
        let late = telemetry(&r, Delivery::Stream, Some(-20_000));
        r.command(100, h, ClientMsg::command(9, Action::PlaylistSelect { item_id: ItemId(1) }));
        r.command(200, g, late);
        let told = r
            .tick(2_000)
            .into_iter()
            .any(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::ProgressBatch { .. } }));
        assert!(!told, "it was about the start before this one");
    }

    #[test]
    fn delivery_fallback_notice() {
        let (mut r, _, g) = playing_room();
        // No ping told of the download itself: it failed too soon.
        let effects = r.command(0, g, fell_back(&r));
        assert!(
            has_notice(&effects, |a| *a == NoticeAction::DeliveryFellBack { participant_id: g })
        );
    }

    #[test]
    fn chat_history_capped_at_50_and_in_welcome() {
        let mut r = room();
        let h = host(&mut r);
        let effects = r.command(7, h, ClientMsg::Chat { text: "hello".into() });
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Broadcast { msg: ServerMsg::Event(Event::Chat(c)) } if c.text == "hello" && c.nickname == "host"
        )));
        for i in 0..60 {
            r.command(1_000 * (i + 1), h, ClientMsg::Chat { text: format!("m{i}") });
        }
        let joined = r
            .join(
                100_000,
                JoinRequest {
                    nickname: "late".into(),
                    role: JoinRole::Guest,
                    session_token: "x".into(),
                },
            )
            .unwrap();
        let Effect::Send { msg: ServerMsg::Welcome(w), .. } = &joined.effects[0] else { panic!() };
        assert_eq!(w.chat_history.len(), 50);
        assert_eq!(w.chat_history.last().unwrap().text, "m59");
    }

    #[test]
    fn chat_over_500_chars_rejected() {
        let mut r = room();
        let h = host(&mut r);
        assert!(r.command(0, h, ClientMsg::Chat { text: "x".repeat(501) }).is_empty());
        assert!(r.command(0, h, ClientMsg::Chat { text: "   ".into() }).is_empty());
        assert!(!r.command(0, h, ClientMsg::Chat { text: "x".repeat(500) }).is_empty());
    }
}

mod persist {
    use super::*;

    #[test]
    fn persist_roundtrip() {
        let mut r = room();
        let h = host(&mut r);
        r.command(
            0,
            h,
            ClientMsg::command(1, Action::SetControlMode { mode: ControlMode::Selected }),
        );
        let urls =
            ["u1", "u2", "u3"].map(|u| Source::Url { url: format!("https://x.org/{u}") }).to_vec();
        add(&mut r, 0, h, urls, None);
        r.command(0, h, ClientMsg::command(2, Action::PlaylistSelect { item_id: ItemId(2) }));
        status(&mut r, 0, h, 2, ready());
        r.command(0, h, ClientMsg::command(3, Action::Seek { position_ms: 40_000 }));
        let saved = r.persisted(2000);
        assert_eq!(saved.version, 1);
        assert_eq!(saved.position_ms, 42_000);

        let json = serde_json::to_string(&saved).unwrap();
        let back: PersistedState = serde_json::from_str(&json).unwrap();
        let mut restored = Room::restore(config(), back);
        assert_eq!(restored.playlist(), r.playlist());
        assert_eq!(restored.state().control_mode, ControlMode::Selected);
        let p = restored.playback();
        assert_eq!(p.item_id, Some(ItemId(2)));
        assert_eq!(p.position_ms, 42_000);
        assert!(!p.wants_to_play());
        assert!(p.wait().is_none());

        let h2 = host(&mut restored);
        add(&mut restored, 0, h2, vec![Source::Url { url: "https://x.org/u4".into() }], None);
        assert_eq!(playlist_ids(&restored).last(), Some(&4), "ids go on after a restore");
    }

    /// The playlist keeps who added each link, and the app opens its own links without
    /// asking: after a restart, a newcomer must not get the id of someone who added one.
    #[test]
    fn after_a_restart_nobody_gets_the_id_of_who_added_an_item() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "mallory");
        add(&mut r, 0, g, vec![Source::Url { url: "https://evil.example/x".into() }], None);
        let saved = r.persisted(1000);
        let mut restored = Room::restore(config(), saved);
        let first = host(&mut restored);
        let second = join(&mut restored, "alice");
        for newcomer in [first, second] {
            assert!(newcomer != h && newcomer != g, "{newcomer:?} was taken before");
        }
    }

    /// A state saved before positions were bounded may hold anything.
    #[test]
    fn a_saved_position_beyond_any_length_is_bounded() {
        let mut r = room();
        let h = host(&mut r);
        add(&mut r, 0, h, vec![Source::Url { url: "https://x.org/u1".into() }], None);
        r.command(0, h, ClientMsg::command(2, Action::PlaylistSelect { item_id: ItemId(1) }));
        let mut saved = r.persisted(0);
        saved.position_ms = u64::MAX;
        let restored = Room::restore(config(), saved);
        assert_eq!(restored.playback().position_ms, 24 * 3600 * 1000);
    }

    #[test]
    fn restore_has_no_participants() {
        let mut r = room();
        host(&mut r);
        let restored = Room::restore(config(), r.persisted(0));
        assert!(restored.state().participants.is_empty());
    }
}

mod review_fixes {
    use super::*;

    #[test]
    fn player_closed_survives_item_change_and_does_not_block() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(
            &mut r,
            0,
            h,
            vec![
                Source::Url { url: "https://a/".into() },
                Source::Url { url: "https://b/".into() },
            ],
            None,
        );
        status(&mut r, 0, g, 1, PlayerReport::Closed);
        r.command(10, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(2) }));
        assert_eq!(participant(&r, g).unwrap().status, PlayerReport::Closed);
        assert_eq!(r.playback().wait().unwrap().waiting_for, vec![h]);
        status(&mut r, 20, h, 2, ready());
        assert!(r.playback().wait().is_none());
    }

    #[test]
    fn huge_seek_without_duration_does_not_overflow() {
        let mut r = room();
        let h = host(&mut r);
        add(&mut r, 0, h, vec![Source::Url { url: "https://a/".into() }], None);
        status(&mut r, 0, h, 1, ready());
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        r.command(10, h, ClientMsg::command(2, Action::Seek { position_ms: u64::MAX }));
        assert!(r.playback().is_playing());
        let _ = r.playback().expected_position_ms(1_000_000);
        r.tick(1_000_000);
        let _ = r.persisted(2_000_000);
    }

    #[test]
    fn item_ended_ignored_during_hold_and_at_start() {
        let mut r = room();
        let h = host(&mut r);
        add(
            &mut r,
            0,
            h,
            vec![
                Source::Url { url: "https://a/".into() },
                Source::Url { url: "https://b/".into() },
            ],
            None,
        );
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(2) }));
        // Waiting for the start, duration unknown: a stale end must not skip item 2.
        ended(&mut r, 100, h, 2);
        r.tick(5_000);
        assert_eq!(r.playback().item_id, Some(ItemId(2)));
        // Selected again, it is over only once some of it has played.
        r.command(10_000, h, ClientMsg::command(2, Action::PlaylistSelect { item_id: ItemId(2) }));
        status(&mut r, 10_000, h, 2, ready());
        ended(&mut r, 10_800, h, 2);
        assert!(r.playback().is_playing(), "too early");
        r.tick(13_000);
        assert!(!r.playback().is_playing(), "a clip of a second does end");
    }

    #[test]
    fn left_and_kicked_notices_come_before_the_room_update() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        let effects = r.leave(0, g);
        let notice = effects
            .iter()
            .position(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::Event(_) }))
            .unwrap();
        let room_update = effects
            .iter()
            .position(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::Room(_) }))
            .unwrap();
        assert!(notice < room_update, "{effects:?}");
        let g2 = join(&mut r, "guest2");
        let effects = r.command(0, h, ClientMsg::command(1, Action::Kick { participant_id: g2 }));
        let notice = effects
            .iter()
            .position(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::Event(_) }))
            .unwrap();
        let room_update = effects
            .iter()
            .position(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::Room(_) }))
            .unwrap();
        assert!(notice < room_update, "{effects:?}");
    }
}

mod v2 {
    use super::*;

    fn waiting_room() -> (Room, ParticipantId, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(&mut r, 0, h, vec![Source::Url { url: "https://a/".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 0, h, 1, ready());
        assert!(r.playback().wait().is_some(), "waiting for the guest");
        (r, h, g)
    }

    #[test]
    fn host_can_start_without_waiting() {
        let (mut r, h, _) = waiting_room();
        let effects = r.command(5_000, h, ClientMsg::command(2, Action::StartWithoutWaiting));
        let p = r.playback();
        assert!(p.wait().is_none());
        assert!(p.is_playing());
        assert_eq!(p.at_server_ms, 5_000);
        assert!(has_notice(&effects, |a| *a == NoticeAction::WaitEnded));
    }

    #[test]
    fn whoever_controls_may_start_without_the_others() {
        let (mut r, h, g) = waiting_room();
        let mode = |mode| ClientMsg::command(2, Action::SetControlMode { mode });
        r.command(0, h, mode(ControlMode::HostOnly));
        let effects = r.command(0, g, ClientMsg::command(3, Action::StartWithoutWaiting));
        assert_denied(&effects, g, 3, ErrorCode::NotPermitted);
        assert!(r.playback().wait().is_some());
        r.command(0, h, mode(ControlMode::Everyone));
        r.command(0, g, ClientMsg::command(4, Action::StartWithoutWaiting));
        assert!(r.playback().is_playing());
    }

    #[test]
    fn progress_carries_drift() {
        let (mut r, h, _) = waiting_room();
        r.command(0, h, telemetry(&r, Delivery::Local, Some(-42)));
        let effects = r.tick(2_000);
        let entries = effects
            .iter()
            .find_map(|e| match e {
                Effect::Broadcast { msg: ServerMsg::ProgressBatch { entries } } => {
                    Some(entries.clone())
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(entries[0].drift_ms, Some(-42));
    }

    fn progress_batch(effects: &[Effect]) -> Option<Vec<ProgressEntry>> {
        effects.iter().find_map(|e| match e {
            Effect::Broadcast { msg: ServerMsg::ProgressBatch { entries } } => {
                Some(entries.clone())
            }
            _ => None,
        })
    }

    /// A drift measured before a pause, seek or speed change says nothing about the new
    /// position: it is forgotten until the participant measures again.
    #[test]
    fn playback_change_forgets_measured_drift() {
        let changes: [fn() -> ClientMsg; 4] = [
            || ClientMsg::command(5, Action::Pause { position_ms: None }),
            || ClientMsg::command(5, Action::Seek { position_ms: 30_000 }),
            || ClientMsg::command(5, Action::SetSpeed { speed: 1.5 }),
            || ClientMsg::command(5, Action::Play { position_ms: Some(1_000) }),
        ];
        for change in changes {
            let (mut r, h, _) = waiting_room();
            r.command(0, h, ClientMsg::command(2, Action::StartWithoutWaiting));
            let drift = telemetry(&r, Delivery::Local, Some(169));
            r.command(0, h, drift);
            assert_eq!(progress_batch(&r.tick(2_000)).unwrap()[0].drift_ms, Some(169));
            r.command(3_000, h, change());
            let entries = progress_batch(&r.tick(5_000)).expect("the change is broadcast");
            assert_eq!(entries[0].drift_ms, None, "after {:?}", change());
        }
    }
}

/// The server ends items itself: by the file's own duration when it knows it, otherwise
/// when every active participant reached the end (spec §6.1, "End of item").
mod item_end {
    use super::*;

    fn library_room(duration_ms: Option<u64>) -> (Room, ParticipantId, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        let info = |id: &str| FileInfo { duration_ms, ..file_info(id) };
        r.set_library(0, vec![info("a"), info("b")]);
        add(&mut r, 0, h, vec![file_src("a"), file_src("b")], None);
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(1) }));
        status(&mut r, 0, h, 1, ready());
        status(&mut r, 0, g, 1, ready());
        assert!(r.playback().is_playing());
        (r, h, g)
    }

    /// Who reached the end was remembered until the next item: played again, the last link
    /// stopped at once.
    #[test]
    fn the_last_link_can_be_watched_again() {
        let mut r = room();
        let h = host(&mut r);
        add(&mut r, 0, h, vec![Source::Url { url: "https://a/".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 0, h, 1, ready());
        ended(&mut r, 60_000, h, 1);
        r.tick(60_250);
        assert!(!r.playback().wants_to_play(), "over");
        r.command(70_000, h, ClientMsg::command(2, Action::Play { position_ms: Some(0) }));
        r.tick(70_250);
        assert!(r.playback().is_playing(), "it plays again, not stops at once");
    }

    /// A player at its end does not report it again after a pause that is a little behind.
    #[test]
    fn a_pause_does_not_take_the_end_back() {
        let (mut r, h, g) = library_room(None);
        ended(&mut r, 60_000, g, 1);
        r.command(60_100, h, ClientMsg::command(2, Action::Pause { position_ms: Some(60_000) }));
        r.command(61_000, h, ClientMsg::command(3, Action::Play { position_ms: Some(60_000) }));
        ended(&mut r, 61_500, h, 1);
        assert_eq!(r.playback().item_id, Some(ItemId(2)), "both reached the end");
    }

    /// Who has reached the end stands there and does not report it again, whatever the
    /// others do a little past it.
    #[test]
    fn a_change_just_past_the_end_does_not_take_the_end_back() {
        for msg in [
            ClientMsg::command(2, Action::Pause { position_ms: None }),
            ClientMsg::command(2, Action::Play { position_ms: None }),
            ClientMsg::command(2, Action::SetSpeed { speed: 1.25 }),
        ] {
            let (mut r, h, g) = library_room(None);
            status(&mut r, 0, h, 1, opened(Some(60_000), None));
            ended(&mut r, 61_000, g, 1);
            r.command(62_000, h, msg.clone());
            r.command(62_500, h, ClientMsg::command(3, Action::Play { position_ms: None }));
            ended(&mut r, 63_000, h, 1);
            assert_eq!(r.playback().item_id, Some(ItemId(2)), "{msg:?}");
        }
    }

    /// Nor after a jump too short for their player to follow.
    #[test]
    fn a_short_jump_back_does_not_take_the_end_back() {
        let (mut r, h, g) = library_room(None);
        ended(&mut r, 60_000, g, 1);
        r.command(60_100, h, ClientMsg::command(2, Action::Seek { position_ms: 58_900 }));
        r.tick(60_250);
        assert_eq!(r.playback().item_id, Some(ItemId(1)), "the host still watches");
        ended(&mut r, 61_500, h, 1);
        assert_eq!(r.playback().item_id, Some(ItemId(2)), "both reached the end");
    }

    /// Watching again from the start, the ends of the first time do not end it early, also
    /// when whoever had not reached the end leaves.
    #[test]
    fn the_ends_of_the_first_time_do_not_cut_the_second() {
        let (mut r, h, g) = library_room(None);
        ended(&mut r, 60_000, h, 1);
        r.command(60_100, h, ClientMsg::command(2, Action::Seek { position_ms: 0 }));
        r.leave(61_000, g);
        r.tick(110_000);
        assert_eq!(r.playback().item_id, Some(ItemId(1)), "50 s in");
        status(&mut r, 110_000, h, 1, ready());
        ended(&mut r, 120_100, h, 1);
        assert_eq!(r.playback().item_id, Some(ItemId(2)));
    }

    #[test]
    fn a_very_short_link_can_be_watched_again() {
        let mut r = room();
        let h = host(&mut r);
        add(&mut r, 0, h, vec![Source::Url { url: "https://a/".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 0, h, 1, opened(Some(900), None));
        ended(&mut r, 900, h, 1);
        assert!(!r.playback().wants_to_play(), "over");
        r.command(5_000, h, ClientMsg::command(2, Action::Play { position_ms: Some(0) }));
        r.tick(5_250);
        assert!(r.playback().is_playing());
    }

    #[test]
    fn the_files_own_duration_is_sent_and_beats_reports() {
        let (mut r, _, g) = library_room(Some(90_000));
        assert_eq!(r.playlist()[0].duration_ms, Some(90_000));
        status(&mut r, 0, g, 1, opened(Some(1_000), None));
        assert_eq!(r.playlist()[0].duration_ms, Some(90_000));
    }

    #[test]
    fn the_room_moves_on_at_the_end_even_with_nobody_watching() {
        let (mut r, h, g) = library_room(Some(10_000));
        status(&mut r, 100, h, 1, PlayerReport::Closed);
        r.disconnected(200, g);
        assert!(
            r.tick(9_999)
                .iter()
                .all(|e| !matches!(e, Effect::Broadcast { msg: ServerMsg::Playback(_) }))
        );
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
        let effects = r.tick(10_000);
        assert_eq!(last_playback(&effects).item_id, Some(ItemId(2)));
    }

    #[test]
    fn players_cannot_end_an_item_whose_duration_the_server_knows() {
        let (mut r, h, g) = library_room(Some(60_000));
        for pid in [h, g] {
            assert!(ended(&mut r, 20_000, pid, 1).is_empty());
        }
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
        r.tick(60_000);
        assert_eq!(r.playback().item_id, Some(ItemId(2)));
    }

    #[test]
    fn a_paused_or_waiting_room_does_not_move_on() {
        let (mut r, h, _) = library_room(Some(10_000));
        r.command(5_000, h, ClientMsg::command(2, Action::Pause { position_ms: None }));
        r.tick(60_000);
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
        r.test_set_wait(Some((WaitReason::Stalled, h)));
        r.command(60_000, h, ClientMsg::command(3, Action::Play { position_ms: None }));
        r.tick(120_000);
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
    }

    #[test]
    fn the_last_item_stops_at_its_end() {
        let mut r = room();
        let h = host(&mut r);
        r.set_library(0, vec![FileInfo { duration_ms: Some(10_000), ..file_info("a") }]);
        add(&mut r, 0, h, vec![file_src("a")], None);
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(1) }));
        status(&mut r, 0, h, 1, ready());
        let p = last_playback(&r.tick(10_500));
        assert_eq!((p.item_id, !p.wants_to_play(), p.position_ms), (Some(ItemId(1)), true, 10_000));
        assert!(r.tick(11_000).is_empty(), "stays there");
    }

    #[test]
    fn one_participant_alone_cannot_end_a_link() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(
            &mut r,
            0,
            h,
            vec![
                Source::Url { url: "https://a/".into() },
                Source::Url { url: "https://b/".into() },
            ],
            None,
        );
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(1) }));
        status(&mut r, 0, h, 1, ready());
        // The guest lies first: a 1 ms duration, then "ended".
        status(&mut r, 0, g, 1, opened(Some(1), None));
        r.tick(5_000);
        assert!(ended(&mut r, 5_000, g, 1).is_empty());
        assert_eq!(r.playback().item_id, Some(ItemId(1)), "the guest cannot skip");
        status(&mut r, 5_000, h, 1, opened(Some(30_000), None));
        ended(&mut r, 30_000, h, 1);
        assert_eq!(r.playback().item_id, Some(ItemId(2)), "everyone has reached the end");
    }

    #[test]
    fn a_link_moves_on_late_if_a_player_never_reports_its_end() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(
            &mut r,
            0,
            h,
            vec![
                Source::Url { url: "https://a/".into() },
                Source::Url { url: "https://b/".into() },
            ],
            None,
        );
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(1) }));
        status(&mut r, 0, h, 1, opened(Some(30_000), None));
        status(&mut r, 0, g, 1, ready());
        ended(&mut r, 30_000, h, 1);
        r.tick(39_000);
        assert_eq!(r.playback().item_id, Some(ItemId(1)), "the guest may still be playing");
        r.tick(40_000);
        assert_eq!(r.playback().item_id, Some(ItemId(2)), "10 s after the reported end");
    }

    #[test]
    fn a_clip_shorter_than_the_start_guard_still_ends() {
        let mut r = room();
        let h = host(&mut r);
        add(
            &mut r,
            0,
            h,
            vec![
                Source::Url { url: "https://a/".into() },
                Source::Url { url: "https://b/".into() },
            ],
            None,
        );
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(1) }));
        status(&mut r, 0, h, 1, opened(Some(2_000), None));
        assert!(ended(&mut r, 500, h, 1).is_empty(), "a stale EOF");
        ended(&mut r, 2_000, h, 1);
        r.tick(2_000);
        assert_eq!(r.playback().item_id, Some(ItemId(2)));
    }

    #[test]
    fn participants_who_left_do_not_hold_up_the_end() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(
            &mut r,
            0,
            h,
            vec![
                Source::Url { url: "https://a/".into() },
                Source::Url { url: "https://b/".into() },
            ],
            None,
        );
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(1) }));
        status(&mut r, 0, h, 1, ready());
        status(&mut r, 0, g, 1, ready());
        status(&mut r, 1_000, h, 1, PlayerReport::Closed);
        ended(&mut r, 20_000, g, 1);
        assert_eq!(r.playback().item_id, Some(ItemId(2)));
    }
}

/// Whoever has the invite link must not be able to grow the server's state or flood the
/// others without bound.
mod limits {
    use super::*;

    fn urls(n: usize) -> Vec<Source> {
        (0..n).map(|i| Source::Url { url: format!("https://example.org/{i}") }).collect()
    }

    fn denied_code(effects: &[Effect]) -> Option<ErrorCode> {
        effects.iter().find_map(|e| match e {
            Effect::Send { msg: ServerMsg::Denied { code, .. }, .. } => Some(code.clone()),
            _ => None,
        })
    }

    #[test]
    fn playlist_stops_growing_at_its_limit() {
        let mut r = room();
        let h = host(&mut r);
        assert_eq!(denied_code(&add(&mut r, 0, h, urls(MAX_PLAYLIST_ITEMS - 1), None)), None);
        let full = ErrorCode::PlaylistFull { max_items: MAX_PLAYLIST_ITEMS as u32 };
        assert_eq!(denied_code(&add(&mut r, 0, h, urls(2), None)), Some(full.clone()));
        assert_eq!(r.playlist().len(), MAX_PLAYLIST_ITEMS - 1, "all or nothing");
        assert_eq!(denied_code(&add(&mut r, 0, h, urls(1), None)), None);
        assert_eq!(denied_code(&add(&mut r, 0, h, urls(1), None)), Some(full));
        assert_eq!(r.playlist().len(), MAX_PLAYLIST_ITEMS);
    }

    /// A thousand links of the longest allowed kind would make a playlist of megabytes,
    /// which everyone gets with each change: the text of the playlist is limited too.
    #[test]
    fn playlist_stops_growing_at_its_size_limit() {
        let mut r = room();
        let h = host(&mut r);
        let long = |i: usize| Source::Url {
            url: format!("https://example.org/{i:04}/{}", "a".repeat(MAX_URL_CHARS - 40)),
        };
        let mut added = 0;
        let too_big = loop {
            let batch: Vec<_> = (added..added + 10).map(long).collect();
            match denied_code(&add(&mut r, 0, h, batch, None)) {
                None => added += 10,
                Some(code) => break code,
            }
            assert!(added < MAX_PLAYLIST_ITEMS, "never refused");
        };
        assert_eq!(too_big, ErrorCode::PlaylistTooBig { max_bytes: MAX_PLAYLIST_BYTES as u32 });
        assert_eq!(r.playlist().len(), added, "all or nothing");
        let bytes: usize = r.playlist().iter().map(item_bytes).sum();
        assert!(bytes <= MAX_PLAYLIST_BYTES, "{bytes}");
        let short = vec![Source::Url { url: "https://example.org/x".into() }];
        assert_eq!(denied_code(&add(&mut r, 0, h, short, None)), None, "short ones still fit");
    }

    #[test]
    fn overlong_url_is_refused() {
        let mut r = room();
        let h = host(&mut r);
        let long = format!("https://example.org/{}", "a".repeat(MAX_URL_CHARS));
        let effects = add(&mut r, 0, h, vec![Source::Url { url: long }], None);
        assert_eq!(denied_code(&effects), Some(ErrorCode::InvalidRequest));
        assert!(r.playlist().is_empty());
    }

    /// A link that players could read with another host than the check is refused, so
    /// that no client opens a site nobody was asked about; the others are kept in the
    /// form every client reads the same way.
    #[test]
    fn links_are_kept_plain_and_normalized() {
        let mut r = room();
        let h = host(&mut r);
        for bad in
            ["https://youtube.com\\@evil.example/v", "file:///etc/passwd", "https://u@x.org/"]
        {
            let effects = add(&mut r, 0, h, vec![Source::Url { url: bad.into() }], None);
            assert_eq!(denied_code(&effects), Some(ErrorCode::InvalidRequest), "{bad}");
        }
        assert!(r.playlist().is_empty());
        add(&mut r, 0, h, vec![Source::Url { url: " HTTPS://Example.ORG/v ".into() }], None);
        let item = &r.playlist()[0];
        assert_eq!(item.source, Source::Url { url: "https://example.org/v".into() });
        assert_eq!(item.title, "https://example.org/v");
    }

    fn chat(r: &mut Room, now: u64, pid: ParticipantId) -> bool {
        r.command(now, pid, ClientMsg::Chat { text: "hi".into() })
            .iter()
            .any(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::Event(Event::Chat(_)) }))
    }

    #[test]
    fn chat_allows_a_burst_then_one_message_a_second() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        assert!((0..CHAT_BURST).all(|_| chat(&mut r, 0, g)));
        assert!(!chat(&mut r, 500, g), "flood dropped");
        assert!(chat(&mut r, 0, h), "others can still talk");
        assert!(chat(&mut r, CHAT_REFILL_MS, g));
        assert!(!chat(&mut r, CHAT_REFILL_MS, g));
    }
}

/// What the room does about a participant who falls behind.
mod lag_policy {
    use super::*;

    /// Host and guest ready; the room plays from 0 at time 0.
    fn playing_room() -> (Room, ParticipantId, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(&mut r, 0, h, vec![Source::Url { url: "https://a/".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 0, h, 1, ready());
        status(&mut r, 0, g, 1, ready());
        assert!(r.playback().is_playing(), "{:?}", r.playback());
        (r, h, g)
    }

    fn drift(r: &mut Room, now: u64, pid: ParticipantId, ms: i64) {
        let msg = telemetry(r, Delivery::Stream, Some(ms));
        r.command(now, pid, msg);
    }

    fn follow_slowest(r: &mut Room, h: ParticipantId) {
        r.command(
            0,
            h,
            ClientMsg::command(7, Action::SetLagPolicy { policy: LagPolicy::FollowSlowest }),
        );
    }

    #[test]
    fn only_the_host_sets_it_and_everyone_hears() {
        let (mut r, h, g) = playing_room();
        let msg = |req_id| {
            ClientMsg::command(req_id, Action::SetLagPolicy { policy: LagPolicy::FollowSlowest })
        };
        assert_denied(&r.command(0, g, msg(5)), g, 5, ErrorCode::NotHost);
        assert_eq!(r.state().lag_policy, LagPolicy::CatchUpAlone);
        let effects = r.command(0, h, msg(6));
        assert_eq!(r.state().lag_policy, LagPolicy::FollowSlowest);
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Broadcast { msg: ServerMsg::Room(s) } if s.lag_policy == LagPolicy::FollowSlowest
        )));
        assert!(has_notice(&effects, |a| *a
            == NoticeAction::LagPolicyChanged { policy: LagPolicy::FollowSlowest }));
        assert!(effects.contains(&Effect::Persist));
    }

    #[test]
    fn by_default_the_room_plays_on() {
        let (mut r, _, g) = playing_room();
        drift(&mut r, 10_000, g, -5_000);
        r.tick(10_000);
        assert_eq!(r.playback().expected_position_ms(10_000), 10_000);
    }

    #[test]
    fn the_room_goes_back_to_the_slowest() {
        let (mut r, h, g) = playing_room();
        follow_slowest(&mut r, h);
        drift(&mut r, 10_000, h, -50);
        drift(&mut r, 10_000, g, -1_500);
        let effects = r.tick(10_000);
        assert_eq!(r.playback().expected_position_ms(10_000), 8_500);
        assert!(
            effects.iter().any(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::Playback(_) }))
        );
        assert!(has_notice(&effects, |a| *a
            == NoticeAction::WentBackFor { participant_id: g, back_ms: 1_500 }));
        // Measured against the old position: not used twice.
        r.tick(10_250);
        assert_eq!(r.playback().expected_position_ms(10_250), 8_750);
    }

    #[test]
    fn a_small_lag_is_left_to_the_participant() {
        let (mut r, h, g) = playing_room();
        follow_slowest(&mut r, h);
        drift(&mut r, 10_000, g, -(FOLLOW_SLOWEST_MS as i64) + 1);
        r.tick(10_000);
        assert_eq!(r.playback().expected_position_ms(10_000), 10_000);
    }

    #[test]
    fn a_buffering_or_absent_participant_does_not_pull_the_room_back() {
        let (mut r, h, g) = playing_room();
        follow_slowest(&mut r, h);
        drift(&mut r, 10_000, g, -5_000);
        // Long stalls are what the stall wait is for.
        status(&mut r, 10_000, g, 1, PlayerReport::Stalled);
        r.tick(10_000);
        assert_eq!(r.playback().expected_position_ms(10_000), 10_000);
        status(&mut r, 10_000, g, 1, ready());
        drift(&mut r, 10_000, g, -5_000);
        r.disconnected(10_000, g);
        r.tick(10_000);
        assert_eq!(r.playback().expected_position_ms(10_000), 10_000);
    }

    #[test]
    fn a_paused_room_stays_where_it_is() {
        let (mut r, h, g) = playing_room();
        follow_slowest(&mut r, h);
        drift(&mut r, 10_000, g, -2_000);
        r.command(10_000, h, ClientMsg::command(9, Action::Pause { position_ms: Some(10_000) }));
        drift(&mut r, 10_000, g, -2_000);
        r.tick(10_000);
        assert_eq!(r.playback().position_ms, 10_000);
    }

    /// Someone without rights cannot rewind the room at will by reporting a lag.
    #[test]
    fn a_claimed_lag_moves_the_room_back_little_and_seldom() {
        let (mut r, h, g) = playing_room();
        r.command(
            0,
            h,
            ClientMsg::command(8, Action::SetControlMode { mode: ControlMode::HostOnly }),
        );
        follow_slowest(&mut r, h);
        // An hour behind is no lag: such a player jumps, or buffers.
        drift(&mut r, 60_000, g, -3_600_000);
        r.tick(60_000);
        assert_eq!(r.playback().expected_position_ms(60_000), 60_000);
        // Far behind: back by at most MAX_GO_BACK_MS.
        drift(&mut r, 60_000, g, -30_000);
        r.tick(60_000);
        assert_eq!(r.playback().expected_position_ms(60_000), 60_000 - MAX_GO_BACK_MS);
        // And not again right away.
        drift(&mut r, 61_000, g, -2_000);
        r.tick(61_000);
        assert_eq!(r.playback().expected_position_ms(61_000), 61_000 - MAX_GO_BACK_MS);
        drift(&mut r, 60_000 + GO_BACK_EVERY_MS, g, -2_000);
        r.tick(60_000 + GO_BACK_EVERY_MS);
        let now = 60_000 + GO_BACK_EVERY_MS;
        assert_eq!(r.playback().expected_position_ms(now), now - MAX_GO_BACK_MS - 2_000);
    }

    #[test]
    fn the_policy_survives_a_restart() {
        let (mut r, h, _) = playing_room();
        follow_slowest(&mut r, h);
        let restored = Room::restore(config(), r.persisted(1_000));
        assert_eq!(restored.state().lag_policy, LagPolicy::FollowSlowest);
    }
}

mod ready_check {
    use super::*;

    fn ready_check(r: &mut Room, h: ParticipantId, on: bool) -> Vec<Effect> {
        r.command(0, h, ClientMsg::command(7, Action::SetReadyCheck { on }))
    }

    /// Host and guest in a room with the check on; item 1 just started (waiting).
    fn starting_room() -> (Room, ParticipantId, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        ready_check(&mut r, h, true);
        add(&mut r, 0, h, vec![Source::Url { url: "https://a/".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        (r, h, g)
    }

    fn is_ready(r: &Room, pid: ParticipantId) -> bool {
        participant(r, pid).unwrap().ready
    }

    /// [`starting_room`] with both loaded and ready: item 1 plays.
    fn watching_room() -> (Room, ParticipantId, ParticipantId) {
        let (mut r, h, g) = starting_room();
        for pid in [h, g] {
            status(&mut r, 0, pid, 1, ready());
            press_ready(&mut r, 0, pid, true);
        }
        assert!(r.playback().is_playing(), "{:?}", r.playback());
        (r, h, g)
    }

    fn pause(r: &mut Room, now: u64, pid: ParticipantId) -> Vec<Effect> {
        r.command(now, pid, ClientMsg::command(20, Action::Pause { position_ms: None }))
    }

    fn play(r: &mut Room, now: u64, pid: ParticipantId) -> Vec<Effect> {
        r.command(now, pid, ClientMsg::command(21, Action::Play { position_ms: None }))
    }

    /// Ready is about the start of an item. Taken back while watching (an older app
    /// had a tick for it), it changes nothing, and nobody is told: the room pauses and
    /// resumes as without the check.
    #[test]
    fn ready_counts_only_at_the_start_of_an_item() {
        let (mut r, h, g) = watching_room();
        assert!(press_ready(&mut r, 1_000, g, false).is_empty());
        assert!(is_ready(&r, g));
        pause(&mut r, 2_000, h);
        play(&mut r, 3_000, h);
        assert_eq!(r.playback().wait(), None);
        assert!(r.playback().is_playing(), "{:?}", r.playback());
    }

    /// Whoever joins while an item plays missed its start: they count as ready instead of
    /// keeping the room from resuming after the next pause. Joining at the start, they
    /// are asked like everyone.
    #[test]
    fn a_latecomer_is_ready_but_not_at_the_start() {
        let (mut r, h, _) = watching_room();
        let late = join(&mut r, "late");
        assert!(is_ready(&r, late));
        pause(&mut r, 1_000, h);
        play(&mut r, 2_000, h);
        assert!(r.playback().is_playing(), "{:?}", r.playback());

        let (mut r, _, _) = starting_room();
        let early = join(&mut r, "early");
        assert!(!is_ready(&r, early));
    }

    #[test]
    fn only_the_host_turns_it_on_and_everyone_hears() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        let msg = |req_id| ClientMsg::command(req_id, Action::SetReadyCheck { on: true });
        assert_denied(&r.command(0, g, msg(5)), g, 5, ErrorCode::NotHost);
        assert!(!r.state().ready_check, "off by default");
        let effects = r.command(0, h, msg(6));
        assert!(r.state().ready_check);
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Broadcast { msg: ServerMsg::Room(s) } if s.ready_check
        )));
        assert!(has_notice(&effects, |a| *a == NoticeAction::ReadyCheckChanged { on: true }));
        assert!(effects.contains(&Effect::Persist));
    }

    #[test]
    fn the_start_waits_for_everyone_to_press_ready() {
        let (mut r, h, g) = starting_room();
        status(&mut r, 0, h, 1, ready());
        status(&mut r, 0, g, 1, ready());
        assert!(r.playback().wait().is_some(), "loaded is not enough");
        let effects = press_ready(&mut r, 100, h, true);
        assert!(is_ready(&r, h));
        assert!(has_notice(&effects, |a| *a == NoticeAction::ReadyChanged { ready: true }));
        assert!(r.playback().wait().is_some(), "the guest has not pressed it");
        press_ready(&mut r, 200, g, true);
        assert!(r.playback().is_playing(), "{:?}", r.playback());
    }

    /// Alone in the room nobody is there to wait for: loaded is enough. Once someone else
    /// is in, Ready counts again.
    #[test]
    fn alone_the_start_does_not_wait_for_ready() {
        let mut r = room();
        let h = host(&mut r);
        ready_check(&mut r, h, true);
        add(&mut r, 0, h, vec![Source::Url { url: "https://a/".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 0, h, 1, ready());
        assert!(r.playback().is_playing(), "{:?}", r.playback());

        let g = join(&mut r, "guest");
        add(&mut r, 0, h, vec![Source::Url { url: "https://b/".into() }], None);
        r.command(0, h, ClientMsg::command(2, Action::PlaylistSelect { item_id: ItemId(2) }));
        status(&mut r, 0, h, 2, ready());
        status(&mut r, 0, g, 2, ready());
        assert!(r.playback().wait().is_some(), "two in the room: Ready counts");
    }

    /// A player closed when the item started is not waited for; once it opens, its owner is
    /// part of the start like everyone else, instead of the room starting without the file.
    #[test]
    fn a_player_opened_during_the_start_is_waited_for() {
        let mut r = room();
        let h = host(&mut r);
        // In the room too (so Ready counts), with the player closed as well.
        let g = join(&mut r, "guest");
        ready_check(&mut r, h, true);
        r.test_set_status(h, PlayerReport::Closed);
        r.test_set_status(g, PlayerReport::Closed);
        add(&mut r, 0, h, vec![Source::Url { url: "https://a/".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        assert_eq!(r.playback().wait().unwrap().waiting_for, vec![]);

        let effects = status(&mut r, 10, h, 1, PlayerReport::Loading);
        assert_eq!(last_playback(&effects).wait().unwrap().waiting_for, vec![h], "announced");
        status(&mut r, 20, h, 1, ready());
        assert!(r.playback().wait().is_some(), "loaded, but Ready not pressed");
        press_ready(&mut r, 30, h, true);
        assert!(r.playback().is_playing(), "{:?}", r.playback());
    }

    /// Whoever joins while an item waits to start is waited for like everyone, and the
    /// others are told: otherwise the item starts before their player has it.
    #[test]
    fn a_newcomer_at_the_start_is_waited_for() {
        let (mut r, h, g) = starting_room();
        let early = join(&mut r, "early");
        assert!(r.playback().wait().unwrap().waiting_for.contains(&early));
        for pid in [h, g] {
            status(&mut r, 0, pid, 1, ready());
            press_ready(&mut r, 0, pid, true);
        }
        assert!(r.playback().wait().is_some(), "the newcomer has not loaded it");
        status(&mut r, 0, early, 1, ready());
        assert!(r.playback().wait().is_some(), "nor pressed Ready");
        press_ready(&mut r, 0, early, true);
        assert!(r.playback().is_playing(), "{:?}", r.playback());
    }

    /// Back within the grace period while an item waits to start: waited for as well.
    #[test]
    fn one_back_at_the_start_is_waited_for() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        r.disconnected(0, g);
        add(&mut r, 0, h, vec![Source::Url { url: "https://a/".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        assert_eq!(r.playback().wait().unwrap().waiting_for, vec![h]);
        let back = r.resume(1_000, "sess-guest", "sess-guest-2".into()).unwrap();
        assert_eq!(last_playback(&back.effects).wait().unwrap().waiting_for, vec![h, g]);
        status(&mut r, 1_000, h, 1, ready());
        assert!(r.playback().wait().is_some(), "the guest has not loaded it");
        status(&mut r, 1_000, g, 1, ready());
        assert!(r.playback().is_playing(), "{:?}", r.playback());
    }

    #[test]
    fn pressing_ready_before_the_file_loaded_still_waits_for_the_file() {
        let (mut r, h, g) = starting_room();
        press_ready(&mut r, 0, h, true);
        press_ready(&mut r, 0, g, true);
        status(&mut r, 0, h, 1, ready());
        assert!(r.playback().wait().is_some());
        status(&mut r, 0, g, 1, ready());
        assert!(r.playback().is_playing());
    }

    #[test]
    fn taking_ready_back_keeps_the_room_waiting() {
        let (mut r, h, g) = starting_room();
        status(&mut r, 0, h, 1, ready());
        status(&mut r, 0, g, 1, ready());
        press_ready(&mut r, 0, h, true);
        press_ready(&mut r, 0, h, false);
        press_ready(&mut r, 0, g, true);
        assert!(r.playback().wait().is_some());
        assert!(!is_ready(&r, h));
    }

    #[test]
    fn ready_is_reset_for_every_new_item() {
        let (mut r, h, g) = starting_room();
        add(&mut r, 0, h, vec![Source::Url { url: "https://b/".into() }], None);
        for p in [h, g] {
            status(&mut r, 0, p, 1, ready());
            press_ready(&mut r, 0, p, true);
        }
        assert!(r.playback().is_playing());
        r.command(1_000, h, ClientMsg::command(3, Action::PlaylistSelect { item_id: ItemId(2) }));
        assert!(!is_ready(&r, h) && !is_ready(&r, g));
        for p in [h, g] {
            status(&mut r, 1_000, p, 2, ready());
        }
        assert!(r.playback().wait().is_some(), "waits for Ready again");
    }

    #[test]
    fn turning_it_off_releases_a_room_waiting_only_for_ready() {
        let (mut r, h, g) = starting_room();
        status(&mut r, 0, h, 1, ready());
        status(&mut r, 0, g, 1, ready());
        assert!(r.playback().wait().is_some());
        ready_check(&mut r, h, false);
        assert!(r.playback().is_playing());
    }

    #[test]
    fn without_the_check_ready_changes_nothing() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(&mut r, 0, h, vec![Source::Url { url: "https://a/".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 0, h, 1, ready());
        status(&mut r, 0, g, 1, ready());
        assert!(r.playback().is_playing());
    }

    #[test]
    fn a_stall_hold_does_not_wait_for_ready() {
        let (mut r, h, g) = starting_room();
        for p in [h, g] {
            status(&mut r, 0, p, 1, ready());
            press_ready(&mut r, 0, p, true);
        }
        status(&mut r, 1_000, g, 1, PlayerReport::Stalled);
        r.tick(11_000);
        assert!(r.playback().wait().is_some(), "stalled");
        press_ready(&mut r, 11_000, g, false);
        status(&mut r, 11_500, g, 1, ready());
        assert!(r.playback().wait().is_none(), "{:?}", r.playback());
    }

    #[test]
    fn the_same_ready_twice_tells_nobody() {
        let (mut r, h, _) = starting_room();
        press_ready(&mut r, 0, h, true);
        assert!(press_ready(&mut r, 0, h, true).is_empty());
    }

    #[test]
    fn the_check_survives_a_restart() {
        let (r, _, _) = starting_room();
        let restored = Room::restore(config(), r.persisted(1_000));
        assert!(restored.state().ready_check);
    }
}

mod playlist_modes {
    use super::*;

    /// Three 10 s library files a, b, c; item 1 plays from 0 at time 0.
    fn three_items() -> (Room, ParticipantId, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        let info = |id: &str| FileInfo { duration_ms: Some(10_000), ..file_info(id) };
        r.set_library(0, vec![info("a"), info("b"), info("c")]);
        add(&mut r, 0, h, vec![file_src("a"), file_src("b"), file_src("c")], None);
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(1) }));
        start(&mut r, 0, [h, g], 1);
        (r, h, g)
    }

    fn start(r: &mut Room, now: u64, who: [ParticipantId; 2], item: u64) {
        for p in who {
            status(r, now, p, item, ready());
        }
        assert!(r.playback().is_playing(), "{:?}", r.playback());
    }

    fn repeat(r: &mut Room, pid: ParticipantId, repeat: Repeat) -> Vec<Effect> {
        r.command(0, pid, ClientMsg::command(9, Action::SetRepeat { repeat }))
    }

    fn watched(r: &Room) -> Vec<bool> {
        r.playlist().iter().map(|i| i.watched).collect()
    }

    #[test]
    fn an_item_played_to_its_end_is_watched() {
        let (mut r, _, _) = three_items();
        assert_eq!(watched(&r), [false, false, false]);
        let effects = r.tick(10_000);
        assert_eq!(r.playback().item_id, Some(ItemId(2)));
        assert_eq!(watched(&r), [true, false, false]);
        assert!(effects.contains(&Effect::Persist), "the mark is saved");
        let item = r.playlist()[0].clone();
        assert!(effects.contains(&Effect::Broadcast { msg: ServerMsg::ItemChanged { item } }));
    }

    #[test]
    fn a_skipped_or_left_item_is_not_watched() {
        let (mut r, h, _) = three_items();
        r.command(5_000, h, ClientMsg::command(2, Action::PlaylistSelect { item_id: ItemId(3) }));
        assert_eq!(watched(&r), [false, false, false]);
    }

    #[test]
    fn the_mark_can_be_set_and_cleared_by_those_who_edit_the_playlist() {
        let (mut r, h, g) = three_items();
        let msg = |req_id, watched| {
            ClientMsg::command(req_id, Action::SetWatched { item_id: ItemId(2), watched })
        };
        let effects = r.command(0, h, msg(3, true));
        assert_eq!(watched(&r), [false, true, false]);
        assert!(effects.contains(&Effect::Persist));
        let item = r.playlist()[1].clone();
        assert!(
            effects.contains(&Effect::Broadcast { msg: ServerMsg::ItemChanged { item } }),
            "the item, not the whole playlist: {effects:?}"
        );
        r.command(
            0,
            h,
            ClientMsg::command(4, Action::SetControlMode { mode: ControlMode::HostOnly }),
        );
        assert_denied(&r.command(0, g, msg(5, false)), g, 5, ErrorCode::NotPermitted);
        r.command(0, h, msg(6, false));
        assert_eq!(watched(&r), [false, false, false]);
        let unknown =
            ClientMsg::command(7, Action::SetWatched { item_id: ItemId(99), watched: true });
        assert_denied(&r.command(0, h, unknown), h, 7, ErrorCode::UnknownItem);
    }

    #[test]
    fn repeat_one_plays_the_item_again() {
        let (mut r, h, g) = three_items();
        let effects = repeat(&mut r, h, Repeat::One);
        assert!(has_notice(&effects, |a| *a == NoticeAction::RepeatChanged { repeat: Repeat::One }));
        assert_eq!(r.state().repeat, Repeat::One);
        r.tick(10_000);
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
        assert_eq!(r.playback().expected_position_ms(10_000), 0);
        assert!(r.playback().wait().is_some(), "starts like any new item");
        start(&mut r, 10_000, [h, g], 1);
        assert_eq!(watched(&r), [true, false, false]);
    }

    #[test]
    fn each_start_of_an_item_is_a_new_run() {
        let (mut r, h, g) = three_items();
        let first = r.playback().run.0;
        r.command(1_000, h, ClientMsg::command(2, Action::Pause { position_ms: None }));
        r.command(1_000, h, ClientMsg::command(3, Action::Play { position_ms: None }));
        r.command(1_000, h, ClientMsg::command(4, Action::Seek { position_ms: 0 }));
        assert_eq!(r.playback().run.0, first, "pause and seek stay in the run");
        r.command(1_000, h, ClientMsg::command(5, Action::PlaylistSelect { item_id: ItemId(1) }));
        assert_eq!(r.playback().run.0, first + 1, "the same item selected again");
        start(&mut r, 1_000, [h, g], 1);
        assert_eq!(r.playback().run.0, first + 1, "the end of the wait");
        repeat(&mut r, h, Repeat::One);
        r.tick(11_000);
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
        assert_eq!(r.playback().run.0, first + 2, "repeated");
    }

    #[test]
    fn repeat_all_goes_from_the_last_item_to_the_first() {
        let (mut r, h, g) = three_items();
        repeat(&mut r, h, Repeat::All);
        r.command(0, h, ClientMsg::command(2, Action::PlaylistSelect { item_id: ItemId(3) }));
        start(&mut r, 0, [h, g], 3);
        r.tick(10_000);
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
        assert!(r.playback().wants_to_play());
    }

    #[test]
    fn without_repeat_the_room_stops_after_the_last_item() {
        let (mut r, h, g) = three_items();
        r.command(0, h, ClientMsg::command(2, Action::PlaylistSelect { item_id: ItemId(3) }));
        start(&mut r, 0, [h, g], 3);
        r.tick(10_000);
        assert_eq!(r.playback().item_id, Some(ItemId(3)));
        assert!(!r.playback().wants_to_play());
        assert_eq!(watched(&r), [false, false, true]);
    }

    #[test]
    fn repeat_needs_control() {
        let (mut r, h, g) = three_items();
        r.command(
            0,
            h,
            ClientMsg::command(4, Action::SetControlMode { mode: ControlMode::HostOnly }),
        );
        assert_denied(&repeat(&mut r, g, Repeat::All), g, 9, ErrorCode::NotPermitted);
        assert_eq!(r.state().repeat, Repeat::Off);
    }

    #[test]
    fn shuffle_reorders_only_what_comes_after_the_current_item() {
        let mut r = room();
        let h = host(&mut r);
        let urls: Vec<Source> =
            (0..20).map(|i| Source::Url { url: format!("https://x/{i}") }).collect();
        add(&mut r, 0, h, urls, None);
        r.command(0, h, ClientMsg::command(2, Action::PlaylistSelect { item_id: ItemId(5) }));
        let before = playlist_ids(&r);
        let effects = r.command(1_234, h, ClientMsg::command(3, Action::PlaylistShuffle));
        let after = playlist_ids(&r);
        assert_eq!(after[..5], before[..5], "the current item and those before stay");
        assert_ne!(after[5..], before[5..], "the rest is in another order");
        let mut sorted = after.clone();
        sorted.sort();
        assert_eq!(sorted, before, "nothing lost or doubled");
        assert_eq!(r.playback().item_id, Some(ItemId(5)), "playback is not touched");
        assert!(has_notice(&effects, |a| *a == NoticeAction::PlaylistShuffled));
        assert!(effects.contains(&Effect::Persist));
        // Another moment, another order.
        r.command(99_999, h, ClientMsg::command(4, Action::PlaylistShuffle));
        assert_ne!(playlist_ids(&r), after);
    }

    #[test]
    fn shuffle_needs_control() {
        let (mut r, h, g) = three_items();
        r.command(
            0,
            h,
            ClientMsg::command(4, Action::SetControlMode { mode: ControlMode::HostOnly }),
        );
        let effects = r.command(0, g, ClientMsg::command(5, Action::PlaylistShuffle));
        assert_denied(&effects, g, 5, ErrorCode::NotPermitted);
    }

    #[test]
    fn repeat_and_marks_survive_a_restart() {
        let (mut r, h, _) = three_items();
        repeat(&mut r, h, Repeat::All);
        r.tick(10_000);
        let restored = Room::restore(config(), r.persisted(10_000));
        assert_eq!(restored.state().repeat, Repeat::All);
        assert_eq!(watched(&restored), [true, false, false]);
    }

    #[test]
    fn a_state_file_from_before_reads_as_unwatched_without_repeat() {
        let old = r#"{"version":1,"playlist":[{"item_id":1,"source":{"kind":"Url","url":"u"},
            "title":"t","subtitles":[],"added_by":1}],"next_item_id":2,"current":1,
            "position_ms":0,"control_mode":"Everyone"}"#;
        let state: PersistedState = serde_json::from_str(old).unwrap();
        let r = Room::restore(config(), state);
        assert_eq!(r.state().repeat, Repeat::Off);
        assert_eq!(watched(&r), [false]);
    }
}

/// What one participant sends cannot make the room send everyone a lot.
mod amplification {
    use super::*;

    fn denied_code(effects: &[Effect]) -> Option<ErrorCode> {
        effects.iter().find_map(|e| match e {
            Effect::Send { msg: ServerMsg::Denied { code, .. }, .. } => Some(code.clone()),
            _ => None,
        })
    }

    fn rooms(effects: &[Effect]) -> usize {
        effects
            .iter()
            .filter(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::Room(_) }))
            .count()
    }

    fn with_item() -> (Room, ParticipantId, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(&mut r, 0, h, vec![Source::Url { url: "https://x.org/a".into() }], None);
        (r, h, g)
    }

    #[test]
    fn reported_texts_are_one_short_line() {
        let (mut r, _, g) = with_item();
        let message = format!("bad\nline\u{202E}{}", "x".repeat(10_000));
        status(&mut r, 0, g, 1, PlayerReport::Failed { message });
        let Some(PlayerReport::Failed { message }) = participant(&r, g).map(|p| p.status) else {
            panic!("failed status kept")
        };
        assert_eq!(message.chars().count(), MAX_REPORTED_CHARS);
        assert!(message.starts_with("bad linex"), "{message:?}");

        let title = Some(format!("A\tB{}", "t".repeat(10_000)));
        status(&mut r, 0, g, 1, opened(Some(u64::MAX), title));
        let item = &r.playlist()[0];
        assert!(item.title.starts_with("A B") && item.title.chars().count() == MAX_REPORTED_CHARS);
        assert_eq!(item.duration_ms, None, "a length of ages is no length");
    }

    #[test]
    fn the_same_status_again_changes_nothing() {
        let (mut r, _, g) = with_item();
        status(&mut r, 0, g, 1, ready());
        r.tick(250);
        assert!(status(&mut r, 300, g, 1, ready()).is_empty());
        assert_eq!(rooms(&r.tick(500)), 0);
    }

    /// Statuses and Ready go out with the next tick, once, however often they change.
    #[test]
    fn status_and_ready_changes_go_out_once_a_tick() {
        let (mut r, _, g) = with_item();
        r.tick(0);
        let mut effects = Vec::new();
        for i in 0..20u64 {
            let s = if i % 2 == 0 { PlayerReport::Stalled } else { ready() };
            effects.extend(status(&mut r, 10 + i, g, 1, s));
            effects.extend(press_ready(&mut r, 10 + i, g, i % 2 == 0));
        }
        assert_eq!(rooms(&effects), 0, "not at once");
        assert_eq!(rooms(&r.tick(250)), 1);
        assert_eq!(rooms(&r.tick(500)), 0);
    }

    /// The playlist can be long: it goes out when it changes, not with every status.
    #[test]
    fn statuses_do_not_resend_the_playlist() {
        let (mut r, _, g) = with_item();
        r.tick(0);
        let mut effects = status(&mut r, 10, g, 1, PlayerReport::Stalled);
        effects.extend(press_ready(&mut r, 10, g, true));
        effects.extend(r.tick(250));
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::Playlist { .. } }))
        );
        assert_eq!(rooms(&effects), 1);
    }

    #[test]
    fn ready_flipped_too_often_is_ignored() {
        let (mut r, _, g) = with_item();
        let notices = (0..100u64)
            .map(|i| press_ready(&mut r, i, g, i % 2 == 0))
            .filter(|e| has_notice(e, |a| matches!(a, NoticeAction::ReadyChanged { .. })))
            .count();
        assert_eq!(notices, CHANGE_BURST as usize);
        // Later, one more is fine.
        assert!(!participant(&r, g).unwrap().ready, "the last flip taken was to not ready");
        let later = press_ready(&mut r, 100_000, g, true);
        assert!(has_notice(&later, |a| matches!(a, NoticeAction::ReadyChanged { .. })));
    }

    #[test]
    fn playlist_changes_too_fast_are_refused() {
        let (mut r, h, _) = with_item();
        let mut refused = 0;
        for i in 0..(CHANGE_BURST + 5) {
            let effects =
                r.command(0, h, ClientMsg::command(i, Action::SetRepeat { repeat: Repeat::All }));
            if denied_code(&effects) == Some(ErrorCode::TooManyRequests) {
                refused += 1;
            }
        }
        // The add of the item took one change already.
        assert_eq!(refused, 6);
    }

    /// The hub carries these out and writes a file for each.
    #[test]
    fn new_links_and_folder_changes_too_fast_are_refused() {
        for action in [
            Action::RotateInvite,
            Action::AddMediaFolder { path: "/m".into(), name: None },
            Action::RemoveMediaFolder { name: "M".into() },
        ] {
            let mut r = room();
            let h = host(&mut r);
            let refused = (0..CHANGE_BURST + 5).filter(|_| r.admit(0, h, &action).is_err()).count();
            assert_eq!(refused, 5, "{action:?}");
        }
    }

    /// A host clears what a troublemaker added, then removes them and changes the link: it
    /// must change, or they are back at once.
    #[test]
    fn many_playlist_changes_leave_room_for_a_new_link() {
        let mut r = room();
        let h = host(&mut r);
        let edit = Action::SetRepeat { repeat: Repeat::All };
        while r.admit(0, h, &edit).is_ok() {}
        assert_eq!(r.admit(0, h, &Action::RotateInvite), Ok(()));
    }

    /// Each one moves every player in the room.
    #[test]
    fn playback_commands_too_fast_are_refused() {
        let (mut r, h, g) = with_item();
        let moved = |effects: &[Effect]| {
            effects.iter().any(|e| matches!(e, Effect::Broadcast { msg: ServerMsg::Playback(_) }))
        };
        let (mut taken, mut refused) = (0, 0);
        for i in 0..(PLAYBACK_BURST + 5) {
            let msg = match i % 4 {
                0 => ClientMsg::command(i, Action::Seek { position_ms: u64::from(i) * 1_000 }),
                1 => ClientMsg::command(i, Action::Pause { position_ms: None }),
                2 => ClientMsg::command(i, Action::Play { position_ms: None }),
                _ => ClientMsg::command(i, Action::SetSpeed { speed: 1.5 }),
            };
            let effects = r.command(0, h, msg);
            if moved(&effects) {
                taken += 1;
            }
            if denied_code(&effects) == Some(ErrorCode::TooManyRequests) {
                refused += 1;
            }
        }
        assert_eq!((taken, refused), (PLAYBACK_BURST, 5));
        let seek = |req_id| ClientMsg::command(req_id, Action::Seek { position_ms: 9_000 });
        assert!(moved(&r.command(0, g, seek(100))), "everyone has their own");
        assert!(moved(&r.command(PLAYBACK_REFILL_MS, h, seek(101))), "a few a second go through");
        assert!(!moved(&r.command(PLAYBACK_REFILL_MS, h, seek(102))));
    }
}

/// A client that keeps sending what the server cannot read.
mod protocol_errors {
    use super::*;

    #[test]
    fn three_in_a_minute_cost_the_place_in_the_room() {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        assert!(r.protocol_error(0, g).is_empty(), "once: only that connection is closed");
        assert!(r.protocol_error(30_000, g).is_empty());
        let effects = r.protocol_error(50_000, g);
        assert!(participant(&r, g).is_none(), "the third: out of the room");
        assert!(!r.session_valid("sess-guest"), "its session no longer resumes");
        assert!(has_notice(&effects, |a| *a == NoticeAction::Left));
        assert!(participant(&r, h).is_some());
    }

    #[test]
    fn errors_a_minute_apart_do_not_add_up() {
        let mut r = room();
        let g = join(&mut r, "guest");
        for i in 0..5 {
            r.protocol_error(i * 61_000, g);
        }
        assert!(participant(&r, g).is_some());
    }
}

/// What the room knew of someone before a gap is not what it knows after it.
mod gaps {
    use super::*;

    /// Host and guest with links 1 and 2, the first chosen; the host has loaded it.
    fn starting() -> (Room, ParticipantId, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        let links = ["https://a/", "https://b/"].map(|url| Source::Url { url: url.into() });
        add(&mut r, 0, h, links.to_vec(), None);
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(1) }));
        status(&mut r, 0, h, 1, ready());
        (r, h, g)
    }

    fn playing() -> (Room, ParticipantId, ParticipantId) {
        let (mut r, h, g) = starting();
        status(&mut r, 0, g, 1, ready());
        assert!(r.playback().is_playing());
        (r, h, g)
    }

    #[test]
    fn a_stall_that_outlives_the_connection_still_holds_the_room() {
        let (mut r, _, g) = playing();
        status(&mut r, 1_000, g, 1, PlayerReport::Stalled);
        r.disconnected(2_000, g);
        r.resume(3_000, "sess-guest", "new".into()).unwrap();
        status(&mut r, 3_000, g, 1, PlayerReport::Stalled);
        r.tick(12_000);
        assert!(r.playback().is_playing(), "counted from when they were back");
        r.tick(13_000);
        assert!(r.playback().wait().is_some());
    }

    #[test]
    fn a_lag_from_before_the_connection_dropped_does_not_take_the_room_back() {
        let (mut r, h, g) = playing();
        let policy = LagPolicy::FollowSlowest;
        r.command(0, h, ClientMsg::command(7, Action::SetLagPolicy { policy }));
        let lag = telemetry(&r, Delivery::Stream, Some(-1_500));
        r.command(12_000, g, lag);
        r.disconnected(12_100, g);
        r.resume(30_000, "sess-guest", "new".into()).unwrap();
        r.tick(30_000);
        assert_eq!(r.playback().expected_position_ms(30_000), 30_000);
    }

    /// Whoever is at the end while the item waits to start stays there: nothing more is
    /// heard of it, and the item must not wait for it once the others are there.
    #[test]
    fn an_end_reached_while_the_start_waits_counts() {
        let (mut r, h, g) = starting();
        r.command(1_000, h, ClientMsg::command(8, Action::Seek { position_ms: 60_000 }));
        status(&mut r, 1_200, h, 1, PlayerReport::Ended);
        status(&mut r, 5_000, g, 1, ready());
        assert!(r.playback().is_playing());
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
        status(&mut r, 5_500, g, 1, PlayerReport::Ended);
        assert_eq!(r.playback().item_id, Some(ItemId(2)));
    }

    /// A report kept for later is out of date once a newer one is in.
    #[test]
    fn a_kept_report_does_not_undo_a_newer_one() {
        let (mut r, _, g) = playing();
        for i in 0..=REPORT_BURST {
            let player = if i % 2 == 0 { PlayerReport::Stalled } else { ready() };
            status(&mut r, 1_000, g, 1, player);
        }
        status(&mut r, 1_000, g, 1, PlayerReport::Stalled);
        status(&mut r, 9_000, g, 1, ready());
        r.tick(9_250);
        let guest = r.state().participants.into_iter().find(|p| p.id == g).unwrap();
        assert_eq!(guest.status, ready());
    }
}

/// What one participant can do to the others by being slow, flapping or coming back.
mod one_against_all {
    use super::*;

    /// A link both play; the guest has been buffering long enough to hold the room.
    fn held_by_a_stall() -> (Room, ParticipantId, ParticipantId) {
        let (mut r, h, g) = both_play_a_link();
        status(&mut r, 1_000, g, 1, PlayerReport::Stalled);
        r.tick(11_000);
        assert_eq!(r.playback().wait().map(|h| h.reason), Some(WaitReason::Stalled));
        (r, h, g)
    }

    fn both_play_a_link() -> (Room, ParticipantId, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        add(&mut r, 0, h, vec![Source::Url { url: "https://a/".into() }], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 0, h, 1, ready());
        status(&mut r, 0, g, 1, ready());
        assert!(r.playback().is_playing());
        (r, h, g)
    }

    #[test]
    fn a_stall_the_host_did_not_wait_for_does_not_hold_again() {
        let (mut r, h, _) = held_by_a_stall();
        r.command(12_000, h, ClientMsg::command(2, Action::StartWithoutWaiting));
        r.tick(12_250);
        r.tick(60_000);
        assert_eq!(r.playback().wait(), None);
    }

    #[test]
    fn a_new_stall_after_the_hosts_start_holds_again() {
        let (mut r, h, g) = held_by_a_stall();
        r.command(12_000, h, ClientMsg::command(2, Action::StartWithoutWaiting));
        status(&mut r, 20_000, g, 1, ready());
        status(&mut r, 30_000, g, 1, PlayerReport::Stalled);
        r.tick(35_000);
        assert_eq!(r.playback().wait(), None, "not yet long enough");
        r.tick(40_000);
        assert!(r.playback().wait().is_some());
    }

    #[test]
    fn falling_back_to_streaming_is_told_once_per_item() {
        let (mut r, _, g) = both_play_a_link();
        let mut told = 0;
        for now in 0..50 {
            let download = telemetry(&r, Delivery::Download { bytes: 0, total: 1 }, None);
            for msg in [download, fell_back(&r)] {
                told += r.command(now, g, msg).len();
            }
        }
        assert_eq!(told, 1);
    }

    #[test]
    fn coming_back_again_and_again_is_limited() {
        let mut r = room();
        let g = join(&mut r, "guest");
        let mut token = "sess-guest".to_owned();
        let mut back = 0;
        for i in 0..100 {
            let next = format!("t{i}");
            match r.resume(0, &token, next.clone()) {
                Ok(_) => {
                    back += 1;
                    token = next;
                }
                Err(e) => assert_eq!(e, ErrorCode::TooManyRequests),
            }
        }
        assert_eq!(back, RESUME_BURST);
        let later = r.resume(RESUME_REFILL_MS, &token, "later".into()).expect("the seat is kept");
        assert_eq!(later.participant_id, g);
    }

    #[test]
    fn joining_and_leaving_again_and_again_is_limited_but_not_for_the_host() {
        let mut r = room();
        let request = |role| JoinRequest { nickname: "x".into(), role, session_token: "s".into() };
        let mut joined = 0;
        for _ in 0..100 {
            match r.join(0, request(JoinRole::Guest)) {
                Ok(j) => {
                    joined += 1;
                    r.leave(0, j.participant_id);
                }
                Err(e) => assert_eq!(e, ErrorCode::TooManyRequests),
            }
        }
        assert_eq!(joined, JOIN_BURST);
        let host = r.join(0, request(JoinRole::Host)).expect("the host always gets in");
        r.leave(0, host.participant_id);
        assert!(r.join(JOIN_REFILL_MS, request(JoinRole::Guest)).is_ok());
    }
}

/// Whoever controls the room may tell it to go on without waiting for someone.
mod do_not_wait {
    use super::*;

    fn set_wait(
        r: &mut Room,
        now: u64,
        by: ParticipantId,
        target: ParticipantId,
        wait: bool,
    ) -> Vec<Effect> {
        r.command(now, by, ClientMsg::command(50, Action::SetWait { participant_id: target, wait }))
    }

    /// Host, two guests, links 1 and 2; the first waits to start, the host is ready.
    fn starting() -> (Room, ParticipantId, ParticipantId, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        let (a, b) = (join(&mut r, "a"), join(&mut r, "b"));
        let links = ["https://a/", "https://b/"].map(|url| Source::Url { url: url.into() });
        add(&mut r, 0, h, links.to_vec(), None);
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(1) }));
        status(&mut r, 0, h, 1, ready());
        (r, h, a, b)
    }

    fn waiting_for(r: &Room) -> Vec<ParticipantId> {
        r.playback().wait().map(|w| w.waiting_for.clone()).unwrap_or_default()
    }

    #[test]
    fn the_room_goes_on_without_whoever_it_does_not_wait_for() {
        let (mut r, h, a, b) = starting();
        set_wait(&mut r, 0, h, a, false);
        assert!(!waiting_for(&r).contains(&a));
        assert!(r.playback().wait().is_some(), "b still counts");
        let effects = set_wait(&mut r, 0, h, b, false);
        assert!(r.playback().is_playing(), "nobody is left to wait for");
        assert!(has_notice(&effects, |n| *n
            == NoticeAction::WaitChanged { participant_id: b, wait: false }));
        // A stall of theirs holds nobody; of someone who counts, it does until told not to.
        set_wait(&mut r, 0, h, b, true);
        status(&mut r, 0, b, 1, ready());
        status(&mut r, 1_000, a, 1, PlayerReport::Stalled);
        r.tick(60_000);
        assert!(r.playback().is_playing());
        status(&mut r, 60_000, b, 1, PlayerReport::Stalled);
        r.tick(70_000);
        assert_eq!(waiting_for(&r), [b]);
        set_wait(&mut r, 70_000, h, b, false);
        assert!(r.playback().is_playing());
        status(&mut r, 71_000, b, 1, ready());
        status(&mut r, 72_000, b, 1, PlayerReport::Stalled);
        r.tick(100_000);
        assert!(r.playback().is_playing());
        // And the next item starts without them.
        r.command(100_000, h, ClientMsg::command(9, Action::PlaylistSelect { item_id: ItemId(2) }));
        assert_eq!(waiting_for(&r), [h]);
    }

    #[test]
    fn waited_for_again_during_a_start_they_hold_it() {
        let (mut r, h, a, b) = starting();
        set_wait(&mut r, 0, h, a, false);
        set_wait(&mut r, 0, h, a, true);
        status(&mut r, 0, b, 1, ready());
        assert!(waiting_for(&r).contains(&a));
        status(&mut r, 0, a, 1, ready());
        assert!(r.playback().is_playing());
    }

    #[test]
    fn a_host_is_always_waited_for() {
        let (mut r, h, a, _) = starting();
        for target in [h, ParticipantId(99)] {
            let effects = set_wait(&mut r, 0, a, target, false);
            assert_denied(&effects, a, 50, ErrorCode::InvalidRequest);
        }
        assert!(participant(&r, h).unwrap().waited_for);
    }

    #[test]
    fn the_mark_survives_a_resume_but_not_a_new_join() {
        let (mut r, h, a, _) = starting();
        set_wait(&mut r, 0, h, a, false);
        r.disconnected(0, a);
        r.resume(1_000, "sess-a", "new".into()).unwrap();
        assert!(!participant(&r, a).unwrap().waited_for);
        assert!(!waiting_for(&r).contains(&a), "back during a start");
        r.leave(2_000, a);
        let again = join_as(&mut r, 3_000, "a", JoinRole::Guest);
        assert!(participant(&r, again).unwrap().waited_for);
    }

    #[test]
    fn an_item_ends_with_nobody_to_wait_for() {
        let (mut r, h, a, b) = starting();
        status(&mut r, 0, h, 1, opened(Some(60_000), None));
        for p in [a, b] {
            set_wait(&mut r, 0, h, p, false);
            status(&mut r, 0, p, 1, ready());
        }
        status(&mut r, 0, h, 1, PlayerReport::Closed);
        assert!(r.playback().is_playing());
        r.tick(30_000);
        status(&mut r, 30_000, a, 1, PlayerReport::Ended);
        r.tick(69_000);
        assert_eq!(r.playback().item_id, Some(ItemId(1)), "one guest does not end it");
        r.tick(70_000);
        assert_eq!(r.playback().item_id, Some(ItemId(2)));
    }

    #[test]
    fn a_broken_link_is_skipped_whatever_the_unwaited_say() {
        for mark_first in [true, false] {
            let (mut r, h, a, b) = starting();
            r.leave(0, b);
            status(&mut r, 0, a, 1, ready());
            if mark_first {
                set_wait(&mut r, 0, h, a, false);
            }
            status(&mut r, 0, h, 1, PlayerReport::Failed { message: "no".into() });
            if !mark_first {
                assert_eq!(r.playback().item_id, Some(ItemId(1)), "a can watch it");
                set_wait(&mut r, 0, h, a, false);
            }
            assert_eq!(r.playback().item_id, Some(ItemId(2)), "marked first: {mark_first}");
        }
    }

    fn hints(effects: &[Effect]) -> Vec<(ParticipantId, ParticipantId)> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Send {
                    to,
                    msg:
                        ServerMsg::Event(Event::Notice {
                            action: NoticeAction::KeepsDelaying { participant_id },
                            ..
                        }),
                } => Some((*to, *participant_id)),
                _ => None,
            })
            .collect()
    }

    /// All three play item 1; the host and `a` control the room, `b` does not.
    fn playing() -> (Room, ParticipantId, ParticipantId, ParticipantId) {
        let (mut r, h, a, b) = starting();
        status(&mut r, 0, a, 1, ready());
        status(&mut r, 0, b, 1, ready());
        let mode = Action::SetControlMode { mode: ControlMode::Selected };
        r.command(0, h, ClientMsg::command(2, mode));
        let give = Action::SetCanControl { participant_id: a, allowed: true };
        r.command(0, h, ClientMsg::command(3, give));
        assert!(r.playback().is_playing());
        (r, h, a, b)
    }

    /// `pid` stalls until the room waits, then goes on; what the tick that waited said.
    fn stall(r: &mut Room, at: u64, pid: ParticipantId) -> Vec<Effect> {
        let item = r.playback().item_id.unwrap().0;
        status(r, at, pid, item, PlayerReport::Stalled);
        let effects = r.tick(at + 10_000);
        assert!(r.playback().wait().is_some());
        status(r, at + 11_000, pid, item, ready());
        assert!(r.playback().is_playing());
        effects
    }

    #[test]
    fn the_third_delay_is_told_to_those_in_control_once() {
        let (mut r, h, a, b) = playing();
        let told: Vec<_> = (0..5).map(|i| hints(&stall(&mut r, 1_000 + i * 20_000, b))).collect();
        assert_eq!(told, [vec![], vec![], vec![(h, b), (a, b)], vec![], vec![]]);
        // The one in control is not told of themself; of a host nobody is.
        let told: Vec<_> =
            (5..8).flat_map(|i| hints(&stall(&mut r, 1_000 + i * 20_000, a))).collect();
        assert_eq!(told, [(h, a)]);
        let told: Vec<_> =
            (8..12).flat_map(|i| hints(&stall(&mut r, 1_000 + i * 20_000, h))).collect();
        assert_eq!(told, []);
    }

    #[test]
    fn going_back_for_someone_is_a_delay_too() {
        let (mut r, h, a, b) = playing();
        let policy = Action::SetLagPolicy { policy: LagPolicy::FollowSlowest };
        r.command(0, h, ClientMsg::command(4, policy));
        let mut told = Vec::new();
        for i in 1..=3 {
            let now = i * 2 * GO_BACK_EVERY_MS;
            r.command(now, b, telemetry(&r, Delivery::Stream, Some(-3_000)));
            told.push(hints(&r.tick(now)));
        }
        assert_eq!(told, [vec![], vec![], vec![(h, b), (a, b)]]);
    }

    #[test]
    fn a_start_counts_only_when_one_alone_is_waited_for() {
        let (mut r, h, a, b) = playing();
        stall(&mut r, 1_000, b);
        stall(&mut r, 21_000, b);
        // The same item from the start: counted anew.
        let select = |id| ClientMsg::command(9, Action::PlaylistSelect { item_id: ItemId(id) });
        r.command(50_000, h, select(1));
        status(&mut r, 50_000, h, 1, ready());
        assert_eq!(hints(&r.tick(100_000)), [], "two are missing: it is slow for everyone");
        status(&mut r, 100_000, a, 1, ready());
        let mut told = Vec::new();
        // However long it takes, one start is one delay.
        for now in (100_250..400_000).step_by(250) {
            told.extend(hints(&r.tick(now)));
        }
        assert_eq!(told, []);
        status(&mut r, 400_000, b, 1, ready());
        assert_eq!(hints(&stall(&mut r, 401_000, b)), []);
        assert_eq!(hints(&stall(&mut r, 421_000, b)), [(h, b), (a, b)], "a start and two stalls");
    }

    #[test]
    fn a_new_item_counts_anew() {
        let (mut r, h, a, b) = playing();
        stall(&mut r, 1_000, b);
        stall(&mut r, 21_000, b);
        r.command(50_000, h, ClientMsg::command(9, Action::PlaylistSelect { item_id: ItemId(2) }));
        for p in [h, a, b] {
            status(&mut r, 50_000, p, 2, ready());
        }
        assert_eq!(hints(&stall(&mut r, 51_000, b)), []);
    }

    /// The ready check needs two people: marking the other one leaves nobody to be Ready for,
    /// even if the start did not wait for them (their player was closed).
    #[test]
    fn with_the_other_one_marked_a_start_needs_no_ready() {
        let mut r = room();
        let h = host(&mut r);
        let a = join(&mut r, "a");
        r.command(0, h, ClientMsg::command(1, Action::SetReadyCheck { on: true }));
        let links = ["https://a/", "https://b/"].map(|url| Source::Url { url: url.into() });
        add(&mut r, 0, h, links.to_vec(), None);
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(1) }));
        status(&mut r, 0, a, 1, PlayerReport::Closed);
        r.command(0, h, ClientMsg::command(1, Action::PlaylistSelect { item_id: ItemId(2) }));
        status(&mut r, 0, h, 2, ready());
        assert_eq!(waiting_for(&r), [h]);
        set_wait(&mut r, 0, h, a, false);
        assert!(r.playback().is_playing(), "{:?}", r.playback());
    }

    /// Those not waited for watch, and nobody else does: an item starts on the server's clock.
    #[test]
    fn an_item_watched_only_by_the_marked_starts_at_once() {
        let (mut r, h, a, b) = starting();
        for p in [a, b] {
            set_wait(&mut r, 0, h, p, false);
        }
        status(&mut r, 0, h, 1, PlayerReport::Closed);
        let select = |r: &mut Room| {
            r.command(0, h, ClientMsg::command(9, Action::PlaylistSelect { item_id: ItemId(2) }));
        };
        select(&mut r);
        assert!(r.playback().is_playing(), "{:?}", r.playback());
        // Nor does it wait for one of them coming back.
        r.disconnected(0, a);
        r.disconnected(0, b);
        select(&mut r);
        assert!(r.playback().wait().is_some(), "nobody has a player open");
        r.resume(0, "sess-a", "new".into()).unwrap();
        assert!(r.playback().is_playing(), "{:?}", r.playback());
    }

    /// With every player closed the item waits for one to open, whoever is marked.
    #[test]
    fn marking_a_closed_player_starts_nothing() {
        let (mut r, h, a, b) = starting();
        for p in [h, a, b] {
            status(&mut r, 0, p, 1, PlayerReport::Closed);
        }
        r.command(0, h, ClientMsg::command(9, Action::PlaylistSelect { item_id: ItemId(2) }));
        set_wait(&mut r, 0, h, a, false);
        assert!(r.playback().wait().is_some());
    }

    #[test]
    fn one_stall_is_one_delay_however_often_the_mark_changes() {
        let (mut r, h, _, b) = playing();
        status(&mut r, 1_000, b, 1, PlayerReport::Stalled);
        let mut told = hints(&r.tick(11_000));
        for t in [12_000, 13_000] {
            set_wait(&mut r, t, h, b, false);
            set_wait(&mut r, t, h, b, true);
            told.extend(hints(&r.tick(t)));
            assert_eq!(waiting_for(&r), [b], "it does hold the room again");
        }
        assert_eq!(told, []);
    }

    #[test]
    fn the_hint_waits_until_someone_in_control_is_there_to_hear_it() {
        let (mut r, h, a, b) = playing();
        r.leave(0, a);
        stall(&mut r, 1_000, b);
        stall(&mut r, 21_000, b);
        status(&mut r, 41_000, b, 1, PlayerReport::Stalled);
        r.disconnected(50_900, h);
        assert_eq!(hints(&r.tick(51_000)), [], "the host is away");
        r.resume(51_500, "sess-host", "new".into()).unwrap();
        status(&mut r, 52_000, b, 1, ready());
        assert_eq!(hints(&stall(&mut r, 61_000, b)), [(h, b)]);
        assert_eq!(hints(&stall(&mut r, 81_000, b)), [], "said once");
    }
}

/// Commands that were on their way when another item started.
mod run_over {
    use super::*;

    /// Item 1 is over, item 2 waits for its start; the run of item 1.
    fn next_item() -> (Room, ParticipantId, RunId) {
        let mut r = room();
        let h = host(&mut r);
        let link = |s: &str| Source::Url { url: s.into() };
        add(&mut r, 0, h, vec![link("https://a/"), link("https://b/")], None);
        r.command(0, h, ClientMsg::command(1, Action::Play { position_ms: None }));
        status(&mut r, 0, h, 1, ready());
        let run = r.playback().run;
        ended(&mut r, 60_000, h, 1);
        assert_eq!(r.playback().item_id, Some(ItemId(2)));
        (r, h, run)
    }

    #[test]
    fn a_position_in_the_item_before_is_refused_in_the_next() {
        for action in [
            Action::Pause { position_ms: Some(60_000) },
            Action::Play { position_ms: Some(60_000) },
            Action::Seek { position_ms: 30_000 },
        ] {
            let (mut r, h, run) = next_item();
            let before = r.playback();
            let effects = r.command(60_050, h, ClientMsg::command_in(run, 2, action));
            assert_denied(&effects, h, 2, ErrorCode::RunOver);
            assert_eq!(r.playback(), before);
        }
    }

    #[test]
    fn a_position_in_the_current_run_is_taken() {
        let (mut r, h, _) = next_item();
        let pause = Action::Pause { position_ms: Some(5_000) };
        r.command(60_050, h, ClientMsg::command_in(r.playback().run, 2, pause));
        assert_eq!(r.playback().position_ms, 5_000);
        assert!(!r.playback().wants_to_play());
    }

    /// Who may not do it is told that, not to try again.
    #[test]
    fn the_right_comes_before_the_run() {
        let (mut r, h, run) = next_item();
        let g = join(&mut r, "guest");
        let host_only = Action::SetControlMode { mode: ControlMode::HostOnly };
        r.command(60_000, h, ClientMsg::command(2, host_only));
        let seek = ClientMsg::command_in(run, 3, Action::Seek { position_ms: 1 });
        assert_denied(&r.command(60_050, g, seek), g, 3, ErrorCode::NotPermitted);
    }
}

/// Where a room would stay for good, or run with nobody there, unless someone stepped in.
mod dead_ends {
    use super::*;

    fn link(n: u32) -> Source {
        Source::Url { url: format!("https://x.org/{n}") }
    }

    fn failed() -> PlayerReport {
        PlayerReport::Failed { message: "x".into() }
    }

    fn act(r: &mut Room, now: u64, pid: ParticipantId, action: Action) -> Vec<Effect> {
        r.command(now, pid, ClientMsg::command(9, action))
    }

    fn select(r: &mut Room, now: u64, pid: ParticipantId, item: u64) -> Vec<Effect> {
        act(r, now, pid, Action::PlaylistSelect { item_id: ItemId(item) })
    }

    /// Host and guest, one-minute files a, b and c in the library, item 1 of `items` chosen.
    fn chosen(items: Vec<Source>) -> (Room, ParticipantId, ParticipantId) {
        let mut r = room();
        let h = host(&mut r);
        let g = join(&mut r, "guest");
        r.set_library(0, library(&["a", "b", "c"]));
        add(&mut r, 0, h, items, None);
        select(&mut r, 0, h, 1);
        (r, h, g)
    }

    fn library(ids: &[&str]) -> Vec<FileInfo> {
        ids.iter().map(|id| FileInfo { duration_ms: Some(60_000), ..file_info(id) }).collect()
    }

    /// The host cannot open the link and the guest, who had not said, goes away.
    #[test]
    fn a_dead_link_is_skipped_when_the_last_who_might_open_it_goes() {
        type Gone = fn(&mut Room, ParticipantId, ParticipantId) -> Vec<Effect>;
        let ways: [(&str, Gone); 4] = [
            ("leaves", |r, _, g| r.leave(1_000, g)),
            ("closes the player", |r, _, g| status(r, 1_000, g, 1, PlayerReport::Closed)),
            ("is removed", |r, h, g| act(r, 1_000, h, Action::Kick { participant_id: g })),
            ("stays away", |r, _, g| {
                r.disconnected(1_000, g);
                assert_eq!(r.playback().item_id, Some(ItemId(1)), "may be back to open it");
                r.tick(61_000)
            }),
        ];
        for (way, gone) in ways {
            let (mut r, h, g) = chosen(vec![link(1), link(2)]);
            status(&mut r, 0, h, 1, failed());
            let effects = gone(&mut r, h, g);
            assert_eq!(r.playback().item_id, Some(ItemId(2)), "{way}");
            let reason = SkipReason::AllFailed;
            assert!(
                has_notice(&effects, |a| *a
                    == NoticeAction::ItemSkipped { item_id: ItemId(1), reason }),
                "{way}"
            );
        }
    }

    /// Nobody pressed Play, or someone paused: what comes in the place of an item that is
    /// skipped or removed waits for Play too.
    #[test]
    fn what_follows_a_skipped_or_removed_item_plays_only_if_the_room_did() {
        for play in [true, false] {
            let (mut r, h, g) = chosen(vec![link(1), link(2), link(3)]);
            if !play {
                act(&mut r, 0, h, Action::Pause { position_ms: None });
            }
            status(&mut r, 0, h, 1, failed());
            status(&mut r, 0, g, 1, failed());
            assert_eq!(r.playback().item_id, Some(ItemId(2)));
            assert_eq!(r.playback().wants_to_play(), play, "skipped");
            for pid in [h, g] {
                status(&mut r, 1_000, pid, 2, ready());
            }
            assert_eq!(r.playback().is_playing(), play);
            act(&mut r, 2_000, h, Action::PlaylistRemove { item_id: ItemId(2) });
            assert_eq!(r.playback().item_id, Some(ItemId(3)));
            assert_eq!(r.playback().wants_to_play(), play, "removed");
        }
    }

    /// The last item is over and the room stands at its end. Play goes on with what was added
    /// since, for a link as for a file.
    #[test]
    fn what_is_added_after_the_end_waits_for_play() {
        for first in [link(1), file_src("a")] {
            let (mut r, h, g) = chosen(vec![first.clone()]);
            for pid in [h, g] {
                status(&mut r, 0, pid, 1, ready());
            }
            for pid in [h, g] {
                status(&mut r, 60_000, pid, 1, PlayerReport::Ended);
            }
            r.tick(60_250);
            add(&mut r, 90_000, h, vec![file_src("b")], None);
            r.tick(90_250);
            assert_eq!(r.playback().item_id, Some(ItemId(1)), "{first:?}");
            assert!(!r.playback().wants_to_play(), "{first:?}");
            act(&mut r, 91_000, h, Action::Play { position_ms: None });
            r.tick(91_250);
            assert_eq!(r.playback().item_id, Some(ItemId(2)), "{first:?}");
            assert!(r.playback().wants_to_play(), "{first:?}");
        }
    }

    /// Both were away when the last other left: nothing new is reported on coming back.
    #[test]
    fn a_dead_link_is_skipped_when_whoever_could_not_open_it_is_back_alone() {
        let (mut r, h, g) = chosen(vec![link(1), link(2)]);
        status(&mut r, 0, h, 1, failed());
        r.disconnected(1_000, h);
        r.leave(2_000, g);
        r.resume(3_000, "sess-host", "new".into()).unwrap();
        assert_eq!(r.playback().item_id, Some(ItemId(2)));
    }

    /// The guest did open it, and may open the player again.
    #[test]
    fn a_link_that_plays_is_not_dead_when_its_player_is_closed() {
        let (mut r, h, g) = chosen(vec![link(1), link(2)]);
        status(&mut r, 0, g, 1, ready());
        status(&mut r, 0, h, 1, failed());
        assert!(r.playback().is_playing());
        status(&mut r, 30_000, g, 1, PlayerReport::Closed);
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
    }
    /// Everyone goes, one after the other, before the item has started.
    #[test]
    fn a_start_with_nobody_left_waits_for_someone() {
        type Gone = fn(&mut Room, ParticipantId) -> Vec<Effect>;
        let ways: [(&str, Gone); 3] = [
            ("left", |r, p| r.leave(1_000, p)),
            ("closed the player", |r, p| status(r, 1_000, p, 1, PlayerReport::Closed)),
            ("lost the connection", |r, p| r.disconnected(1_000, p)),
        ];
        for (way, gone) in ways {
            let (mut r, h, g) = chosen(vec![file_src("a"), file_src("b")]);
            gone(&mut r, h);
            gone(&mut r, g);
            r.tick(120_000);
            assert!(r.playback().wait().is_some(), "{way}: {:?}", r.playback());
            let k = join_as(&mut r, 130_000, "k", JoinRole::Guest);
            assert!(r.playback().wait().is_some(), "{way}: not before it is loaded");
            status(&mut r, 131_000, k, 1, ready());
            assert!(r.playback().is_playing(), "{way}: {:?}", r.playback());
            assert_eq!(r.playback().expected_position_ms(131_000), 0, "{way}");
        }
    }

    /// Who comes back with the item loaded reports nothing new.
    #[test]
    fn a_start_goes_on_when_the_only_one_is_back_ready() {
        let (mut r, h, g) = chosen(vec![file_src("a")]);
        status(&mut r, 0, h, 1, ready());
        r.disconnected(1_000, h);
        r.disconnected(1_000, g);
        assert!(r.playback().wait().is_some());
        r.resume(5_000, "sess-host", "new".into()).unwrap();
        assert!(r.playback().is_playing(), "{:?}", r.playback());
        assert_eq!(r.playback().expected_position_ms(5_000), 0);
    }

    /// With nobody there, no change of the room's settings starts an item either.
    #[test]
    fn a_setting_starts_nothing_with_every_player_closed() {
        let (mut r, h, g) = chosen(vec![file_src("a")]);
        for p in [h, g] {
            status(&mut r, 0, p, 1, PlayerReport::Closed);
        }
        for on in [true, false] {
            act(&mut r, 0, h, Action::SetReadyCheck { on });
        }
        act(&mut r, 0, h, Action::SetWait { participant_id: g, wait: false });
        assert!(r.playback().wait().is_some());
        act(&mut r, 0, h, Action::StartWithoutWaiting);
        assert!(r.playback().is_playing(), "told to");
    }

    /// The one the room buffers for goes, and nobody else watches: it does not run on alone.
    #[test]
    fn a_stall_with_nobody_left_waits_for_someone() {
        let (mut r, h, g) = chosen(vec![file_src("a"), file_src("b")]);
        status(&mut r, 0, h, 1, PlayerReport::Closed);
        status(&mut r, 0, g, 1, ready());
        status(&mut r, 10_000, g, 1, PlayerReport::Stalled);
        r.tick(20_000);
        assert!(r.playback().wait().is_some());
        r.leave(21_000, g);
        r.tick(50_000);
        assert!(r.playback().wait().is_some(), "{:?}", r.playback());
        let k = join_as(&mut r, 60_000, "k", JoinRole::Guest);
        assert_eq!(r.playback().wait().unwrap().waiting_for.last(), Some(&k));
        status(&mut r, 61_000, k, 1, ready());
        assert!(r.playback().is_playing());
        assert_eq!(r.playback().expected_position_ms(61_000), 20_000);
    }
    /// Like a link: without this the room would wait for a player that can.
    #[test]
    fn a_file_nobody_can_open_is_skipped() {
        let (mut r, h, g) = chosen(vec![file_src("a"), file_src("b")]);
        status(&mut r, 0, h, 1, failed());
        assert_eq!(r.playback().item_id, Some(ItemId(1)), "the guest may open it");
        let effects = status(&mut r, 0, g, 1, failed());
        assert_eq!(r.playback().item_id, Some(ItemId(2)));
        let reason = SkipReason::AllFailed;
        assert!(has_notice(&effects, |a| *a
            == NoticeAction::ItemSkipped { item_id: ItemId(1), reason }));
    }
    /// The film goes on: before, the room left it for whatever came after the missing file.
    #[test]
    fn choosing_a_file_that_is_gone_changes_nothing() {
        let (mut r, h, g) = chosen(vec![file_src("a"), file_src("b"), file_src("c")]);
        for p in [h, g] {
            status(&mut r, 0, p, 1, ready());
        }
        r.set_library(0, library(&["a", "c"]));
        let before = r.playback();
        assert_denied(&select(&mut r, 30_000, h, 2), h, 9, ErrorCode::UnknownFile);
        assert_eq!(r.playback(), before);
    }
    /// Everyone in the room has item `item` playing from `now` on.
    fn play(r: &mut Room, now: u64, item: u64) {
        for pid in [ParticipantId(1), ParticipantId(2)] {
            status(r, now, pid, item, ready());
        }
        assert!(r.playback().is_playing(), "{:?}", r.playback());
    }

    fn nobody_opens(r: &mut Room, now: u64, item: u64) {
        for pid in [ParticipantId(1), ParticipantId(2)] {
            status(r, now, pid, item, failed());
        }
    }

    #[test]
    fn repeat_all_goes_past_a_last_file_that_is_gone() {
        let (mut r, h, _) = chosen(vec![file_src("a"), file_src("b"), file_src("c")]);
        act(&mut r, 0, h, Action::SetRepeat { repeat: Repeat::All });
        select(&mut r, 0, h, 2);
        play(&mut r, 0, 2);
        r.set_library(0, library(&["a", "b"]));
        let effects = r.tick(60_000);
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
        assert!(has_notice(&effects, |a| *a
            == NoticeAction::ItemSkipped { item_id: ItemId(3), reason: SkipReason::FileMissing }));
    }

    #[test]
    fn repeat_all_goes_past_a_last_link_that_is_dead() {
        let (mut r, h, _) = chosen(vec![file_src("a"), link(2)]);
        act(&mut r, 0, h, Action::SetRepeat { repeat: Repeat::All });
        // Every round: what was skipped in the one before does not count.
        for round in 0..4 {
            let at = round * 100_000;
            play(&mut r, at, 1);
            r.tick(at + 60_000);
            assert_eq!(r.playback().item_id, Some(ItemId(2)));
            nobody_opens(&mut r, at + 61_000, 2);
            assert_eq!(r.playback().item_id, Some(ItemId(1)), "round {round}");
        }
    }

    /// Going round and round a playlist of dead links would never end.
    #[test]
    fn repeat_all_gives_up_when_nothing_can_be_opened() {
        let (mut r, h, _) = chosen(vec![link(1), link(2), link(3)]);
        act(&mut r, 0, h, Action::SetRepeat { repeat: Repeat::All });
        select(&mut r, 0, h, 2);
        for (at, item) in [(1_000, 2), (2_000, 3), (3_000, 1)] {
            assert_eq!(r.playback().item_id, Some(ItemId(item)));
            nobody_opens(&mut r, at, item);
        }
        assert_eq!(r.playback().stage, Stage::Empty, "each was tried once");
        // Chosen by hand, they are tried anew.
        select(&mut r, 60_000, h, 3);
        nobody_opens(&mut r, 61_000, 3);
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
    }

    /// Whatever the repeat mode, with nothing left to play the last film stays at its end.
    #[test]
    fn with_only_missing_files_left_the_room_stops_at_the_end() {
        for repeat in [Repeat::Off, Repeat::All, Repeat::One] {
            let (mut r, h, _) = chosen(vec![file_src("a"), file_src("b")]);
            act(&mut r, 0, h, Action::SetRepeat { repeat });
            play(&mut r, 0, 1);
            r.set_library(0, Vec::new());
            // The length is no longer the server's own: the players say when it is over.
            for p in [ParticipantId(1), ParticipantId(2)] {
                ended(&mut r, 60_000, p, 1);
            }
            let p = r.playback();
            assert_eq!((p.item_id, &p.stage), (Some(ItemId(1)), &Stage::Paused), "{repeat:?}");
            assert_eq!(p.position_ms, 60_000, "{repeat:?}");
            assert!(r.playlist()[0].watched, "{repeat:?}");
            let again = r.tick(61_000);
            assert!(!has_notice(&again, |_| true), "{repeat:?}: said once: {again:?}");
            assert_eq!(r.playback(), p, "{repeat:?}");
        }
    }
    /// The player lost a film an hour in: its place is not thrown away.
    #[test]
    fn a_file_that_has_played_is_kept_when_its_players_fail() {
        for paused in [false, true] {
            let (mut r, h, g) = chosen(vec![file_src("a"), file_src("b")]);
            play(&mut r, 0, 1);
            r.leave(0, g);
            if paused {
                act(&mut r, 30_000, h, Action::Pause { position_ms: None });
            }
            status(&mut r, 30_000, h, 1, failed());
            assert_eq!(r.playback().item_id, Some(ItemId(1)), "paused: {paused}");
            assert_eq!(r.playback().expected_position_ms(30_000), 30_000);
        }
    }

    /// The guest, with no right to control, is the only one there for a moment.
    #[test]
    fn a_guest_alone_for_a_moment_does_not_throw_the_room_off_what_it_plays() {
        for source in [link as fn(u32) -> Source, |n| file_src(["a", "b", "c"][n as usize - 1])] {
            for closed in [true, false] {
                let (mut r, h, g) = chosen(vec![source(1), source(2)]);
                act(&mut r, 0, h, Action::SetControlMode { mode: ControlMode::HostOnly });
                play(&mut r, 0, 1);
                if closed {
                    status(&mut r, 30_000, h, 1, PlayerReport::Closed);
                } else {
                    r.disconnected(30_000, h);
                }
                status(&mut r, 31_000, g, 1, failed());
                assert_eq!(r.playback().item_id, Some(ItemId(1)), "closed: {closed}");
            }
        }
    }

    /// Whoever lost the connection may be back in time to open it.
    #[test]
    fn an_item_is_not_skipped_while_someone_may_be_back_to_open_it() {
        // Both blink, and the one who cannot open it is back first.
        let (mut r, h, g) = chosen(vec![link(1), link(2)]);
        status(&mut r, 0, g, 1, failed());
        r.disconnected(1_000, h);
        r.disconnected(1_000, g);
        r.resume(2_000, "sess-guest", "new".into()).unwrap();
        assert_eq!(r.playback().item_id, Some(ItemId(1)), "back first");
        r.tick(61_000);
        assert_eq!(r.playback().item_id, Some(ItemId(2)), "the host's place is gone");
        // Another who cannot open it leaves.
        let (mut r, h, g) = chosen(vec![link(1), link(2)]);
        let k = join(&mut r, "k");
        r.disconnected(1_000, h);
        for p in [g, k] {
            status(&mut r, 1_000, p, 1, failed());
        }
        r.leave(2_000, k);
        assert_eq!(r.playback().item_id, Some(ItemId(1)), "another left");
    }

    /// Opening is not playing to the end: links that open and then break are tried once too.
    #[test]
    fn repeat_all_gives_up_when_nothing_plays_to_its_end() {
        let (mut r, h, _) = chosen(vec![link(1), link(2), link(3)]);
        act(&mut r, 0, h, Action::SetRepeat { repeat: Repeat::All });
        for item in 1..=3 {
            let at = item * 10_000;
            assert_eq!(r.playback().item_id, Some(ItemId(item)));
            play(&mut r, at, item);
            nobody_opens(&mut r, at + 5_000, item);
        }
        assert_eq!(r.playback().stage, Stage::Empty);
    }

    #[test]
    fn repeat_all_tries_a_dead_link_once_among_missing_files() {
        let (mut r, h, _) = chosen(vec![link(1), file_src("a"), file_src("b"), file_src("c")]);
        act(&mut r, 0, h, Action::SetRepeat { repeat: Repeat::All });
        r.set_library(0, Vec::new());
        nobody_opens(&mut r, 1_000, 1);
        assert_eq!(r.playback().stage, Stage::Empty);
    }

    #[test]
    fn repeat_all_tries_the_rest_after_dead_links_are_removed() {
        let (mut r, h, _) = chosen((1..=5).map(link).collect());
        act(&mut r, 0, h, Action::SetRepeat { repeat: Repeat::All });
        select(&mut r, 0, h, 3);
        for item in [3, 4] {
            nobody_opens(&mut r, item * 1_000, item);
            act(&mut r, item * 1_000, h, Action::PlaylistRemove { item_id: ItemId(item) });
        }
        nobody_opens(&mut r, 9_000, 5);
        assert_eq!(r.playback().item_id, Some(ItemId(1)));
    }
}

//! The connection and the room as the server tells it.

mod support;

use std::sync::Arc;

use sppy_client_machine::api::{
    AuthToken, ConnState, DelayHint, LibraryProblem, UiCommand, UiEvent,
};
use sppy_client_machine::io::{ConnInput, Effect, Input};
use sppy_proto::*;
use support::*;

#[test]
fn connect_with_an_invite_starts_a_connection() {
    let mut h = Harness::new();
    let effects = h.ui(UiCommand::Connect { address: INVITE.into(), nickname: "ann".into() });
    assert!(
        matches!(&effects[..], [Effect::Connect { auth: AuthToken::Invite(t), nickname, addr }]
            if t == "invitetoken" && nickname == "ann" && addr.host == "example.invalid"
                && addr.pin.as_deref() == Some("pin")),
        "{effects:?}"
    );
    assert_eq!(h.snap().connection, ConnState::Connecting);
}

#[test]
fn an_invite_without_a_token_is_an_error() {
    let mut h = Harness::new();
    let effects = h.ui(UiCommand::Connect {
        address: "sppys://example.invalid:4433".into(),
        nickname: "a".into(),
    });
    assert_eq!(effects, [Effect::Emit(UiEvent::Error("The invite link has no token".into()))]);
    assert_eq!(h.snap().connection, ConnState::Idle);
}

#[test]
fn become_host_connects_to_the_local_listen_address() {
    let mut h = Harness::new();
    let effects = h.ui(UiCommand::BecomeHostConnect {
        listen: "0.0.0.0:4433".parse().unwrap(),
        host_token: "hosttoken".into(),
        nickname: "ann".into(),
        pin: "pin".into(),
    });
    assert!(
        matches!(&effects[..], [Effect::Connect { auth: AuthToken::Host(t), addr, .. }]
            if t == "hosttoken" && addr.host == "127.0.0.1" && addr.port == 4433
                && addr.pin.as_deref() == Some("pin") && addr.token.is_none()),
        "{effects:?}"
    );
}

#[test]
fn the_welcome_fills_the_snapshot() {
    let mut h = Harness::new();
    let mut w = welcome(vec![file_item(1, None)], playback(Some(1), 0, 0, true));
    let said = vec![ChatMessage { from: OTHER, nickname: "bob".into(), text: "hi".into() }];
    w.chat_history = said.clone();
    let effects = h.connected(w.clone());
    assert!(emitted(&effects).contains(&UiEvent::ChatHistory(said.clone())));
    let s = h.snap();
    assert_eq!(s.connection, ConnState::Connected);
    assert_eq!(s.me, Some(ME));
    assert!(!s.is_host);
    assert_eq!(s.room, Some(room()));
    assert_eq!(s.playlist.len(), 1);
    assert_eq!(s.playback.and_then(|p| p.item_id), Some(ItemId(1)));
    // Back after a lost connection: something may have been said meanwhile.
    let again = h.conn(ConnInput::Connected { welcome: w, resumed: true });
    assert!(emitted(&again).contains(&UiEvent::ChatHistory(said)));
}

#[test]
fn motd_is_shown_once_not_on_resume() {
    let mut h = Harness::new();
    let mut w = empty_welcome();
    w.motd = Some("Hello".into());
    let effects = h.connected(w.clone());
    assert!(emitted(&effects).contains(&UiEvent::Motd("Hello".into())));
    let again = h.conn(ConnInput::Connected { welcome: w, resumed: true });
    assert!(!emitted(&again).iter().any(|e| matches!(e, UiEvent::Motd(_))));
}

#[test]
fn requests_carry_increasing_req_ids() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let mut msgs = Vec::new();
    msgs.extend(sent(&h.ui(UiCommand::Play)));
    msgs.extend(sent(&h.ui(UiCommand::Pause)));
    msgs.extend(sent(&h.ui(UiCommand::SetSpeed(1.5))));
    msgs.extend(sent(&h.ui(UiCommand::PlaylistAdd(vec![]))));
    assert_eq!(
        msgs,
        [
            ClientMsg::command(1, Action::Play { position_ms: None }),
            ClientMsg::command(2, Action::Pause { position_ms: None }),
            ClientMsg::command(3, Action::SetSpeed { speed: 1.5 }),
            ClientMsg::command(4, Action::PlaylistAdd { sources: vec![], after: None }),
        ]
    );
}

#[test]
fn nothing_is_sent_without_a_connection() {
    let mut h = Harness::new();
    assert!(sent(&h.ui(UiCommand::Play)).is_empty());
    assert!(sent(&h.ui(UiCommand::Chat("hi".into()))).is_empty());
}

#[test]
fn a_denied_request_is_shown() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let effects = h.msg(ServerMsg::Denied { req_id: 1, code: ErrorCode::NotPermitted });
    assert!(
        emitted(&effects)
            .contains(&UiEvent::Error("Only those who control the room can do that".into()))
    );
}

#[test]
fn kicked_goes_idle_with_an_error() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let effects = h.msg(ServerMsg::Closing { reason: CloseReason::Kicked });
    assert_eq!(emitted(&effects), [UiEvent::Error("You were removed from the room".into())]);
    assert_eq!(h.snap().connection, ConnState::Idle);
}

#[test]
fn a_rejection_is_explained_and_stays_after_the_connection_ends() {
    let mut h = Harness::new();
    h.ui(UiCommand::Connect { address: INVITE.into(), nickname: "me".into() });
    let effects = h.conn(ConnInput::Rejected { code: ErrorCode::BadToken, message: "m".into() });
    let text = sppy_client_machine::notice::reject_text(&ErrorCode::BadToken, "m");
    assert_eq!(emitted(&effects), [UiEvent::Error(text)]);
    h.conn(ConnInput::Ended);
    assert_eq!(h.snap().connection, ConnState::Rejected(ErrorCode::BadToken));
}

#[test]
fn a_lost_connection_reconnects() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    h.conn(ConnInput::Disconnected { reason: "reset".into() });
    assert_eq!(h.snap().connection, ConnState::Reconnecting { attempt: 0, refused: None });
    h.conn(ConnInput::Reconnecting { attempt: 2, reason: "refused".into(), refused: None });
    assert_eq!(h.snap().connection, ConnState::Reconnecting { attempt: 2, refused: None });
}

/// The server is there, it only does not let us in yet: not the same as not reaching it.
#[test]
fn a_refusal_tried_again_is_told_apart_from_an_unreachable_server() {
    let mut h = Harness::new();
    h.ui(UiCommand::Connect { address: INVITE.into(), nickname: "me".into() });
    let refused = Some(ErrorCode::NicknameTaken);
    let reason = "taken".to_owned();
    h.conn(ConnInput::Reconnecting { attempt: 1, reason, refused: refused.clone() });
    assert_eq!(h.snap().connection, ConnState::Reconnecting { attempt: 1, refused });
    h.conn(ConnInput::Reconnecting { attempt: 2, reason: "timed out".into(), refused: None });
    assert_eq!(h.snap().connection, ConnState::Reconnecting { attempt: 2, refused: None });
}

#[test]
fn pin_mismatch_warns_once() {
    let mut h = Harness::new();
    h.ui(UiCommand::Connect { address: INVITE.into(), nickname: "me".into() });
    let reason = format!("tls: {}", sppy_client_machine::PIN_MISMATCH);
    let first =
        h.conn(ConnInput::Reconnecting { attempt: 1, reason: reason.clone(), refused: None });
    assert_eq!(emitted(&first).len(), 1, "{first:?}");
    let second = h.conn(ConnInput::Reconnecting { attempt: 2, reason, refused: None });
    assert!(emitted(&second).is_empty());
}

#[test]
fn a_relay_that_cannot_start_is_an_error() {
    let mut h = Harness::new();
    h.ui(UiCommand::Connect { address: INVITE.into(), nickname: "me".into() });
    let effects = h.input(Input::Relay(Err("busy".into())));
    assert_eq!(emitted(&effects), [UiEvent::Error("Cannot relay the media: busy".into())]);
}

/// The library that was asked for has come.
fn fetched(h: &mut Harness, version: &str, roots: Vec<LibraryNode>) -> Vec<Effect> {
    let list = Ok(LibraryList { version: version.into(), roots });
    h.input(Input::LibraryFetched { list, epoch: h.m.epoch() })
}

fn told(h: &mut Harness, version: &str) -> Vec<Effect> {
    h.msg(ServerMsg::Library { version: version.into() })
}

#[test]
fn the_library_is_fetched_when_it_is_another_one() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let fetch = [Effect::FetchLibrary { epoch: h.m.epoch() }];
    assert_eq!(told(&mut h, "1"), fetch);
    assert!(h.snap().library.is_none(), "still on its way");
    assert_eq!(fetched(&mut h, "1", vec![]), []);
    assert!(h.snap().library.is_some());
    // Over a slow link it is not fetched again after each reconnect.
    h.conn(ConnInput::Disconnected { reason: "lost".into() });
    h.conn(ConnInput::Connected { welcome: empty_welcome(), resumed: true });
    assert_eq!(told(&mut h, "1"), []);
    assert_eq!(told(&mut h, "2"), fetch);
    assert!(h.snap().library.is_some(), "the one before is shown meanwhile");
}

/// One that changes faster than it comes is still shown.
#[test]
fn a_library_that_changes_while_it_is_fetched_is_fetched_once_more() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let fetch = [Effect::FetchLibrary { epoch: h.m.epoch() }];
    told(&mut h, "1");
    assert_eq!(told(&mut h, "2"), [], "one at a time");
    assert_eq!(told(&mut h, "3"), []);
    assert_eq!(fetched(&mut h, "1", vec![]), fetch);
    assert!(h.snap().library.is_some(), "shown all the same");
    assert_eq!(fetched(&mut h, "3", vec![]), []);
    // It was already the next one, of which the room tells only now.
    assert_eq!(told(&mut h, "4"), fetch);
    assert_eq!(fetched(&mut h, "5", vec![]), []);
    assert_eq!(told(&mut h, "5"), []);
}

/// The version is made of what is in it: a file that comes and goes brings the first one back.
#[test]
fn a_library_that_changes_and_changes_back_while_it_is_fetched_is_the_one_shown() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let fetch = [Effect::FetchLibrary { epoch: h.m.epoch() }];
    assert_eq!(told(&mut h, "1"), fetch);
    told(&mut h, "2");
    told(&mut h, "1");
    // Asked for while it was the second one.
    assert_eq!(fetched(&mut h, "2", vec![]), fetch);
    assert_eq!(fetched(&mut h, "1", vec![]), []);
}

#[test]
fn a_library_that_cannot_be_read_is_told_and_the_next_one_is_fetched() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    told(&mut h, "1");
    let epoch = h.m.epoch();
    let effects = h.input(Input::LibraryFetched { list: Err(LibraryProblem::Unreadable), epoch });
    assert!(matches!(&effects[..], [Effect::Emit(UiEvent::Error(_))]), "{effects:?}");
    assert_eq!(told(&mut h, "2"), [Effect::FetchLibrary { epoch }]);
    // What the server before still sends does not count on the next one.
    h.ui(UiCommand::Disconnect);
    h.connected(empty_welcome());
    let list = Ok(LibraryList { version: "2".into(), roots: vec![] });
    h.input(Input::LibraryFetched { list, epoch });
    assert!(h.snap().library.is_none());
}

/// The window says why no library is shown, for as long as that is so.
#[test]
fn why_there_is_no_library_is_known_until_it_comes() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    told(&mut h, "1");
    let epoch = h.m.epoch();
    h.input(Input::LibraryLate { epoch });
    assert_eq!(h.snap().library_problem, Some(LibraryProblem::Late));
    fetched(&mut h, "1", vec![]);
    assert_eq!(h.snap().library_problem, None);
    // More was shared: what is known is no longer what there is.
    told(&mut h, "2");
    h.input(Input::LibraryFetched { list: Err(LibraryProblem::TooLarge), epoch });
    assert_eq!(h.snap().library_problem, Some(LibraryProblem::TooLarge));
    assert!(h.snap().library.is_none());
    assert_eq!(told(&mut h, "1"), [Effect::FetchLibrary { epoch }]);
    fetched(&mut h, "1", vec![]);
    assert_eq!(h.snap().library_problem, None);
}

#[test]
fn the_library_folders_and_invite_arrive_without_asking() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let roots = vec![LibraryNode::Dir { name: "Movies".into(), children: vec![] }];
    h.msg(ServerMsg::Library { version: "1".into() });
    fetched(&mut h, "1", roots.clone());
    h.msg(ServerMsg::InviteToken { token: "new".into() });
    h.msg(ServerMsg::MediaFolders {
        folders: vec![],
        editable: true,
        adding: FolderAdding::Anywhere,
    });
    let s = h.snap();
    assert_eq!(s.library.as_deref(), Some(&roots));
    // A snapshot is made at every step: a large library must not be copied each time.
    let again = h.snap();
    assert!(Arc::ptr_eq(&s.library.unwrap(), &again.library.unwrap()));
    assert!(Arc::ptr_eq(&s.playlist, &again.playlist));
    assert_eq!(s.invite_token.as_deref(), Some("new"));
    assert!(s.server_folders.is_some_and(|f| f.editable));
}

/// Told by the token, so a change made in the terminal or by another host is told as well.
#[test]
fn a_changed_invite_link_is_told_the_first_one_and_the_same_one_are_not() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let mut token = |token: &str| emitted(&h.msg(ServerMsg::InviteToken { token: token.into() }));
    assert_eq!(token("first"), [], "on joining");
    assert_eq!(token("first"), [], "sent again after a reconnect");
    let told = token("second");
    assert!(
        matches!(&told[..], [UiEvent::Notice(t)] if t.contains("invite link has changed")),
        "{told:?}"
    );
}

#[test]
fn the_room_progress_and_clock_follow_the_server() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let mut r = room();
    r.participants[0].is_host = true;
    h.msg(ServerMsg::Room(r.clone()));
    assert!(h.snap().is_host);
    let entry = ProgressEntry {
        participant_id: OTHER,
        item_id: ItemId(1),
        delivery: Delivery::Local,
        drift_ms: Some(5),
    };
    h.msg(ServerMsg::ProgressBatch { entries: vec![entry.clone()] });
    assert_eq!(h.snap().progress.get(&OTHER), Some(&entry));
    h.input(Input::Clock(Some(250)));
    assert_eq!(h.snap().server_offset_ms, Some(250));
}

#[test]
fn an_item_change_replaces_the_item() {
    let mut h = Harness::new();
    h.connected(welcome(vec![file_item(1, None)], playback(None, 0, 0, true)));
    let mut item = file_item(1, Some(fp(1)));
    item.title = "Renamed".into();
    h.msg(ServerMsg::ItemChanged { item: item.clone() });
    assert_eq!(*h.snap().playlist, [item]);
}

#[test]
fn disconnect_forgets_the_server() {
    let mut h = Harness::new();
    h.connected(welcome(vec![file_item(1, None)], playback(Some(1), 0, 0, true)));
    h.msg(ServerMsg::Library { version: "1".into() });
    fetched(&mut h, "1", vec![]);
    h.msg(ServerMsg::InviteToken { token: "t".into() });
    h.input(Input::Clock(Some(250)));
    let effects = h.ui(UiCommand::Disconnect);
    assert_eq!(effects, [Effect::Disconnect]);
    let s = h.snap();
    assert_eq!(s.connection, ConnState::Idle);
    assert_eq!(
        (s.me, s.room, s.playback, s.library, s.invite_token, s.server_offset_ms),
        (None, None, None, None, None, None)
    );
    assert!(s.playlist.is_empty() && s.progress.is_empty());
    // Another server: nothing of the first one goes with the new connection.
    h.ui(UiCommand::Connect { address: INVITE.into(), nickname: "me".into() });
    assert_eq!(*h.snap().playlist, []);
}

#[test]
fn the_delay_hint_goes_away() {
    let hinted = || {
        let mut h = Harness::new();
        h.connected(welcome(vec![file_item(1, None)], playback(Some(1), 0, 1_000, false)));
        assert_eq!(h.snap().delay_hint, None);
        h.msg(ServerMsg::Event(Event::Notice {
            actor: None,
            action: NoticeAction::KeepsDelaying { participant_id: OTHER },
        }));
        let hint = DelayHint { participant_id: OTHER, nickname: "bob".into() };
        assert_eq!(h.snap().delay_hint, Some(hint));
        h
    };
    let mut h = hinted();
    let mut again = playback(Some(1), 0, 2_000, false);
    h.msg(ServerMsg::Playback(PlaybackState { position_ms: 5_000, ..again.clone() }));
    assert!(h.snap().delay_hint.is_some(), "the same run");
    again.run = RunId(7);
    h.msg(ServerMsg::Playback(again));
    assert_eq!(h.snap().delay_hint, None, "another run");

    let mut h = hinted();
    let mut unwaited = room();
    unwaited.participants[1].waited_for = false;
    h.msg(ServerMsg::Room(unwaited));
    h.msg(ServerMsg::Room(room()));
    assert_eq!(h.snap().delay_hint, None, "no longer waited for");

    let mut h = hinted();
    h.ui(UiCommand::DismissDelayHint);
    assert_eq!(h.snap().delay_hint, None, "dismissed");

    let mut h = hinted();
    h.msg(ServerMsg::Room(RoomState { control_mode: ControlMode::HostOnly, ..room() }));
    assert_eq!(h.snap().delay_hint, None, "nothing I could do");
}

fn keeps_delaying(h: &mut Harness, participant_id: ParticipantId) {
    h.msg(ServerMsg::Event(Event::Notice {
        actor: None,
        action: NoticeAction::KeepsDelaying { participant_id },
    }));
}

/// After a restart of the server, ids and runs start anew: the same ones mean others.
#[test]
fn a_new_join_forgets_the_delay_hint() {
    let mut h = Harness::new();
    let item = || vec![file_item(1, None)];
    h.connected(welcome(item(), playback(Some(1), 0, 1_000, false)));
    keeps_delaying(&mut h, OTHER);
    for (resumed, shown) in [(true, true), (false, false)] {
        h.conn(ConnInput::Disconnected { reason: "x".into() });
        let welcome = welcome(item(), playback(Some(1), 0, 1_000, false));
        h.conn(ConnInput::Connected { welcome, resumed });
        assert_eq!(h.snap().delay_hint.is_some(), shown, "resumed: {resumed}");
    }
}

#[test]
fn delay_hints_come_one_after_the_other() {
    let mut h = Harness::new();
    let mut w = welcome(vec![file_item(1, None)], playback(Some(1), 0, 1_000, false));
    let third = ParticipantId(77);
    w.room.participants.push(participant(third, "carol", false));
    h.connected(w);
    keeps_delaying(&mut h, OTHER);
    keeps_delaying(&mut h, third);
    for name in ["bob", "carol"] {
        assert_eq!(h.snap().delay_hint.map(|d| d.nickname), Some(name.into()));
        h.ui(UiCommand::DismissDelayHint);
    }
    assert_eq!(h.snap().delay_hint, None);
}

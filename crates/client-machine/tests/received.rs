//! Text from a server that keeps to no limit: what the app gets of it is short and plain.

mod support;

use sppy_client_machine::api::UiEvent;
use sppy_client_machine::io::{ConnInput, Input};
use sppy_proto::*;
use support::*;

/// As long as a message may be, with what would break a line or hide in it.
fn long() -> String {
    format!("a\nb\u{202E}{}", "x".repeat(4_000_000))
}

/// Short enough to be laid out in every frame.
fn plain(text: &str, max: usize) {
    let n = text.chars().count();
    assert!(n <= max, "{n} characters, at most {max}");
    assert!(text.starts_with("a b"), "{:?}", text.chars().take(9).collect::<String>());
    assert!(!text.contains(['\n', '\u{202E}']));
}

#[test]
fn chat_is_cut_to_what_a_message_may_be() {
    let line = || ChatMessage { from: OTHER, nickname: long(), text: long() };
    let mut h = Harness::new();
    let mut w = empty_welcome();
    w.chat_history = vec![line()];
    let mut events = emitted(&h.connected(w));
    events.extend(emitted(&h.msg(ServerMsg::Event(Event::Chat(line())))));
    let [UiEvent::ChatHistory(old), UiEvent::Chat(new)] = &events[..] else {
        panic!("{} events", events.len())
    };
    for line in [&old[0], new] {
        plain(&line.nickname, MAX_NICKNAME_CHARS);
        plain(&line.text, MAX_CHAT_CHARS);
    }
}

#[test]
fn names_and_reports_of_the_others_are_cut() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let mut r = room();
    r.participants[1].nickname = long();
    r.participants[1].status = PlayerReport::Failed { message: long() };
    h.msg(ServerMsg::Room(r));
    let other = h.snap().room.expect("a room").participants[1].clone();
    plain(&other.nickname, MAX_NICKNAME_CHARS);
    let PlayerReport::Failed { message } = other.status else { panic!("not failed") };
    plain(&message, 300);
}

#[test]
fn titles_and_the_library_are_cut() {
    let mut h = Harness::new();
    let mut item = file_item(1, None);
    item.title = long();
    item.subtitles = vec![Subtitle { index: 0, label: Some(long()), ext: "srt".into() }];
    h.connected(welcome(vec![item.clone()], playback(None, 0, 0, true)));
    let check = |h: &Harness| {
        let mine = h.snap().playlist[0].clone();
        plain_name(&mine.title);
        plain_name(mine.subtitles[0].label.as_deref().expect("a label"));
    };
    check(&h);
    h.msg(ServerMsg::Playlist { items: vec![item.clone()] });
    check(&h);
    h.msg(ServerMsg::ItemChanged { item });
    check(&h);
    let file = LibraryNode::File {
        file_id: FileId("0123456789abcdef".into()),
        name: long(),
        size: 1,
        fingerprint: None,
        subtitles: vec![],
    };
    h.msg(ServerMsg::Library { version: long() });
    let roots = vec![LibraryNode::Dir { name: long(), children: vec![file] }];
    let list = LibraryList { version: long(), roots };
    let effects = h.input(Input::LibraryFetched { list: Some(list), epoch: h.m.epoch() });
    assert_eq!(effects, [], "cut alike, the versions are the same");
    let library = h.snap().library.expect("a library");
    let LibraryNode::Dir { name, children } = &library[0] else { panic!("not a folder") };
    plain_name(name);
    let LibraryNode::File { name, .. } = &children[0] else { panic!("not a file") };
    plain_name(name);
}

/// A file's name keeps its joiners (Persian and emoji need them).
fn plain_name(text: &str) {
    assert!(text.chars().count() <= 1_000);
    assert!(text.starts_with("a b") && !text.contains('\n'));
}

/// It may have lines of its own.
#[test]
fn the_message_of_the_day_is_cut() {
    let mut h = Harness::new();
    let mut w = empty_welcome();
    w.motd = Some(format!("Welcome\nMovie\u{202E} night\n{}", "\n".repeat(4_000_000)));
    let events = emitted(&h.connected(w));
    assert_eq!(events, [UiEvent::Motd("Welcome\nMovie night".into())]);
}

/// Nobody takes it for the app's own.
#[test]
fn a_refusal_in_the_servers_words_says_whose_they_are() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let code = ErrorCode::NotPermitted;
    let events = emitted(&h.conn(ConnInput::Rejected { code, message: long() }));
    let [UiEvent::Error(text)] = &events[..] else { panic!("{} events", events.len()) };
    plain(text.strip_prefix("The server says: ").expect("whose words"), 300);
}

/// It is named in the refusal to open it.
#[test]
fn a_link_that_is_refused_is_not_shown_whole() {
    let mut h = Harness::new();
    let url = format!("file:///{}", "x".repeat(4_000_000));
    let effects = h
        .joined_with_player(welcome(vec![url_item(1, &url, OTHER)], playback(Some(1), 0, 0, true)));
    for event in emitted(&effects) {
        let UiEvent::Error(text) = event else { continue };
        assert!(text.contains("file:///x") && text.chars().count() < 400);
    }
}

/// The window and the player name everyone who is waited for.
#[test]
fn those_waited_for_are_named_once() {
    let waiting = || Wait {
        reason: WaitReason::ItemStart,
        waiting_for: [ME, OTHER].repeat(500_000),
        then_play: true,
    };
    let mut state = playback(Some(1), 0, 0, true);
    state.stage = Stage::Waiting(waiting());
    let named =
        |h: &Harness| h.snap().playback.and_then(|p| p.wait().cloned()).unwrap().waiting_for;
    let mut h = Harness::new();
    h.connected(welcome(vec![file_item(1, None)], state.clone()));
    assert_eq!(named(&h), [ME, OTHER]);
    h.msg(ServerMsg::Playback(state));
    assert_eq!(named(&h), [ME, OTHER]);
    let action = NoticeAction::WaitStarted { wait: waiting() };
    let events = emitted(&h.msg(ServerMsg::Event(Event::Notice { actor: None, action })));
    assert_eq!(events, [UiEvent::Notice("Waiting for me, bob".into())]);
    // Nor any number of people who are not there.
    let strangers = Wait { waiting_for: (1..=100_000).map(ParticipantId).collect(), ..waiting() };
    h.msg(ServerMsg::Playback(PlaybackState {
        stage: Stage::Waiting(strangers),
        ..playback(Some(1), 0, 0, true)
    }));
    assert!(named(&h).len() <= 200);
}

/// It is part of the invite link the window shows.
#[test]
fn the_invite_token_is_cut() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    h.msg(ServerMsg::InviteToken { token: "x".repeat(4_000_000) });
    assert!(h.snap().invite_token.is_some_and(|t| t.len() <= 300));
}

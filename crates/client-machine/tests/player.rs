//! The player's life: started once connected, restarted after a crash, closed by the user.

mod support;

use sppy_client_machine::api::{ConnState, UiCommand, UiEvent};
use sppy_client_machine::io::{
    ConnInput, DownloadInput, Effect, Input, Located, PlayerInput, Purpose,
};
use sppy_player_types::{PlayerCmd, PlayerEvent};
use sppy_proto::*;
use support::*;

fn launches(effects: &[Effect]) -> usize {
    effects.iter().filter(|e| matches!(e, Effect::LaunchPlayer)).count()
}

fn closed_statuses(effects: &[Effect]) -> Vec<RunId> {
    reports(effects)
        .into_iter()
        .filter(|r| r.player == PlayerReport::Closed)
        .map(|r| r.run)
        .collect()
}

#[test]
fn the_player_starts_once_connected() {
    let mut h = Harness::new();
    let effects = h.connected(empty_welcome());
    assert_eq!(launches(&effects), 1);
    assert!(!h.snap().player_open, "not before it is up");
    h.player(PlayerInput::Launched { capabilities: caps() });
    assert!(h.snap().player_open);
    // A reconnect does not start a second one.
    let again = h.conn(ConnInput::Connected { welcome: empty_welcome(), resumed: true });
    assert_eq!(launches(&again), 0);
}

#[test]
fn no_second_launch_while_one_is_under_way() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    assert_eq!(launches(&h.ui(UiCommand::OpenPlayer)), 0);
    assert_eq!(launches(&h.ui(UiCommand::RestartPlayer)), 0);
}

#[test]
fn a_player_that_cannot_start_is_shown_and_told_to_the_room() {
    let mut h = Harness::new();
    h.connected(welcome(vec![file_item(1, None)], playback(Some(1), 0, 0, true)));
    let effects = h.player(PlayerInput::LaunchFailed {
        not_installed: Some(("mpv".into(), "/usr/bin/mpv".into())),
        message: "mpv not found".into(),
    });
    assert_eq!(
        emitted(&effects),
        [UiEvent::PlayerUnavailable(
            "mpv not found (/usr/bin/mpv): install mpv or set its path in Settings".into()
        )]
    );
    assert_eq!(closed_statuses(&effects), [RunId(1)]);
    h.ui(UiCommand::OpenPlayer);
    let other = h.player(PlayerInput::LaunchFailed { not_installed: None, message: "boom".into() });
    assert_eq!(
        emitted(&other),
        [UiEvent::PlayerUnavailable("Cannot start the player: boom".into())]
    );
}

#[test]
fn no_player_is_told_to_the_room_once_per_item() {
    let mut h = Harness::new();
    h.connected(welcome(
        vec![file_item(1, None), file_item(2, None)],
        playback(Some(1), 0, 0, true),
    ));
    let first = h.player(PlayerInput::LaunchFailed { not_installed: None, message: "x".into() });
    assert_eq!(closed_statuses(&first), [RunId(1)]);
    let same = h.msg(ServerMsg::Playback(playback(Some(1), 5_000, 0, true)));
    assert_eq!(closed_statuses(&same), []);
    let next = h.msg(ServerMsg::Playback(playback(Some(2), 0, 0, true)));
    assert_eq!(closed_statuses(&next), [RunId(2)]);
    // A reconnect is a new participant on the server: the player is tried again, and if it
    // still cannot start, the room is told again.
    let again = h.conn(ConnInput::Connected {
        welcome: welcome(vec![file_item(2, None)], playback(Some(2), 0, 0, true)),
        resumed: true,
    });
    assert_eq!(launches(&again), 1);
    let failed = h.player(PlayerInput::LaunchFailed { not_installed: None, message: "x".into() });
    assert_eq!(closed_statuses(&failed), [RunId(2)]);
}

#[test]
fn a_player_closed_by_the_user_is_not_reopened_on_reconnect() {
    let mut h = Harness::new();
    h.joined_with_player(welcome(vec![file_item(1, None)], playback(Some(1), 0, 0, true)));
    h.player(PlayerInput::Gone { code: Some(0) });
    assert!(!h.snap().player_open);
    let again = h.conn(ConnInput::Connected {
        welcome: welcome(vec![file_item(1, None)], playback(Some(1), 0, 0, true)),
        resumed: true,
    });
    assert_eq!(launches(&again), 0);
    assert_eq!(closed_statuses(&again), [RunId(1)]);
    assert_eq!(launches(&h.ui(UiCommand::OpenPlayer)), 1);
}

#[test]
fn a_second_crash_within_a_minute_closes_it() {
    let mut h = Harness::new();
    h.joined_with_player(empty_welcome());
    h.player(PlayerInput::Gone { code: None });
    h.later(10).player(PlayerInput::Launched { capabilities: caps() });
    let effects = h.later(30_000).player(PlayerInput::Gone { code: None });
    assert_eq!(launches(&effects), 0);
    assert!(!h.snap().player_open);
    // After a minute it would have been restarted.
    assert_eq!(launches(&h.ui(UiCommand::OpenPlayer)), 1);
    h.later(10).player(PlayerInput::Launched { capabilities: caps() });
    let late = h.later(61_000).player(PlayerInput::Gone { code: Some(1) });
    assert_eq!(launches(&late), 1);
}

#[test]
fn a_hung_command_kills_and_relaunches_the_player() {
    let mut h = Harness::new();
    h.joined_with_player(empty_welcome());
    let effects = h.player(PlayerInput::CommandFailed {
        cmd: PlayerCmd::Play,
        timed_out: true,
        message: "no answer".into(),
    });
    assert_eq!(effects.iter().filter(|e| matches!(e, Effect::KillPlayer)).count(), 1);
    assert_eq!(launches(&effects), 1);
    assert!(!h.snap().player_open);
    // A second hang within the minute closes it, as a crash would.
    h.later(10).player(PlayerInput::Launched { capabilities: caps() });
    let again = h.later(10).player(PlayerInput::CommandFailed {
        cmd: PlayerCmd::Pause,
        timed_out: true,
        message: "no answer".into(),
    });
    assert_eq!(launches(&again), 0);
    assert!(again.contains(&Effect::KillPlayer));
}

#[test]
fn a_failed_command_that_answered_keeps_the_player() {
    let mut h = Harness::new();
    h.joined_with_player(empty_welcome());
    let effects = h.player(PlayerInput::CommandFailed {
        cmd: PlayerCmd::Play,
        timed_out: false,
        message: "ipc".into(),
    });
    assert_eq!(effects, []);
    assert!(h.snap().player_open);
}

#[test]
fn restart_player_kills_it_and_clears_the_crash_window() {
    let mut h = Harness::new();
    h.joined_with_player(empty_welcome());
    h.player(PlayerInput::Gone { code: None });
    h.later(10).player(PlayerInput::Launched { capabilities: caps() });
    let effects = h.later(10).ui(UiCommand::RestartPlayer);
    assert_eq!(effects.iter().filter(|e| matches!(e, Effect::KillPlayer)).count(), 1);
    assert_eq!(launches(&effects), 1);
    h.later(10).player(PlayerInput::Launched { capabilities: caps() });
    // Not a second crash within the minute: the restart started afresh.
    assert_eq!(launches(&h.later(10).player(PlayerInput::Gone { code: None })), 1);
}

/// Another player or other arguments were picked while the one before was still starting:
/// it started with the old ones.
#[test]
fn a_restart_asked_for_while_the_player_starts_is_made_once_it_is_up() {
    let failed = PlayerInput::LaunchFailed { not_installed: None, message: "old path".into() };
    for (first, kills) in [(PlayerInput::Launched { capabilities: caps() }, 1), (failed, 0)] {
        let mut h = Harness::new();
        h.connected(welcome(vec![file_item(1, None)], playback(Some(1), 0, 0, true)));
        for _ in 0..2 {
            assert_eq!(launches(&h.ui(UiCommand::RestartPlayer)), 0, "one at a time");
        }
        let effects = h.later(10).player(first);
        assert_eq!(launches(&effects), 1);
        assert_eq!(effects.iter().filter(|e| matches!(e, Effect::KillPlayer)).count(), kills);
        assert_eq!(emitted(&effects), [], "the old one's failure is of no interest");
        assert_eq!(player_cmds(&effects), []);
        assert!(!h.snap().player_open);
        let effects = h.later(10).player(PlayerInput::Launched { capabilities: caps() });
        assert_eq!(launches(&effects), 0, "once");
        assert!(h.snap().player_open);
    }
}

/// As a restart of an open player does.
#[test]
fn a_restart_asked_for_while_the_player_starts_clears_the_crash_window() {
    let mut h = Harness::new();
    h.joined_with_player(empty_welcome());
    h.player(PlayerInput::Gone { code: None });
    h.later(10).ui(UiCommand::RestartPlayer);
    for _ in 0..2 {
        h.later(10).player(PlayerInput::Launched { capabilities: caps() });
    }
    assert!(h.snap().player_open);
    assert_eq!(launches(&h.later(10).player(PlayerInput::Gone { code: None })), 1);
}

#[test]
fn chat_and_notices_show_only_in_an_open_player() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let chat = |text: &str| {
        ServerMsg::Event(Event::Chat(ChatMessage {
            from: OTHER,
            nickname: "bob".into(),
            text: text.into(),
        }))
    };
    assert_eq!(player_cmds(&h.msg(chat("before"))), []);
    h.player(PlayerInput::Launched { capabilities: caps() });
    assert_eq!(
        player_cmds(&h.msg(chat("hi"))),
        [PlayerCmd::Osd { text: "bob: hi".into(), duration_ms: 3_000 }]
    );
    let mine = ServerMsg::Event(Event::Chat(ChatMessage {
        from: ME,
        nickname: "me".into(),
        text: "mine".into(),
    }));
    assert_eq!(player_cmds(&h.msg(mine)), [], "my own line is not shown back to me");
    let lost = h.conn(ConnInput::Disconnected { reason: "reset".into() });
    assert_eq!(
        player_cmds(&lost),
        [PlayerCmd::Osd { text: "Connection lost".into(), duration_ms: 3_000 }]
    );
}

#[test]
fn events_of_a_player_that_is_not_open_are_ignored() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let effects = h.event(sppy_player_types::PlayerEvent::Eof);
    assert_eq!(effects, []);
}

/// The first item plays, on its own in the playlist.
fn playing() -> Harness {
    let mut h = Harness::new();
    h.input(Input::LocalScanned { files: 0 });
    let items = vec![file_item(1, Some(fp(1)))];
    h.joined_with_player(welcome(items, playback(Some(1), 0, 0, false)));
    let found = Located { cached: Some("/cache/1".into()), ..Located::default() };
    let epoch = h.m.epoch();
    h.input(Input::Located { item_id: ItemId(1), purpose: Purpose::Current, found, epoch });
    h.event(PlayerEvent::FileLoaded { duration_ms: Some(3_600_000), title: None });
    h.event(PlayerEvent::Pause(false));
    h
}

fn pauses(effects: &[Effect]) -> usize {
    player_cmds(effects).iter().filter(|c| **c == PlayerCmd::Pause).count()
}

#[test]
fn the_player_is_paused_when_nothing_is_left_to_play() {
    let mut h = playing();
    let mut effects = h.msg(ServerMsg::Playlist { items: vec![] });
    effects.extend(h.msg(ServerMsg::Playback(playback(None, 0, 0, true))));
    assert_eq!(pauses(&effects), 1, "{effects:?}");
    // It says so: that was not its user, and there is nothing to tell the room.
    assert_eq!(h.event(PlayerEvent::Pause(true)), []);
    // Whoever plays the film on in the player's window may.
    h.event(PlayerEvent::Pause(false));
    assert_eq!(player_cmds(&h.later(250).input(Input::Tick)), []);
}

/// The server leaves out versions of the playlist: an item may be started that no playlist sent
/// here ever had, as it was removed again.
#[test]
fn the_player_is_paused_when_nothing_is_left_after_an_item_it_never_heard_of() {
    let mut h = playing();
    let mut effects = h.msg(ServerMsg::Playlist { items: vec![] });
    effects.extend(h.msg(ServerMsg::Playback(playback(Some(2), 0, 0, false))));
    effects.extend(h.msg(ServerMsg::Playback(playback(None, 0, 0, true))));
    assert_eq!(pauses(&effects), 1, "{effects:?}");
    // Whoever plays the film on in the player's window may.
    h.event(PlayerEvent::Pause(true));
    h.event(PlayerEvent::Pause(false));
    assert_eq!(player_cmds(&h.later(250).input(Input::Tick)), []);
}

#[test]
fn the_player_is_paused_when_i_leave_the_room() {
    let mut h = playing();
    assert_eq!(pauses(&h.ui(UiCommand::Disconnect)), 1);
    // For another room as well, before that one says what it plays.
    let mut h = playing();
    let connect = UiCommand::Connect { address: INVITE.into(), nickname: "me".into() };
    assert_eq!(pauses(&h.ui(connect)), 1);
}

/// Told to open the item, it has not reported yet that it plays.
#[test]
fn a_player_still_opening_the_item_is_paused_too() {
    let mut h = Harness::new();
    h.input(Input::LocalScanned { files: 0 });
    let items = vec![url_item(1, "https://example.invalid/v", ME)];
    h.joined_with_player(welcome(items, playback(Some(1), 0, 0, false)));
    assert_eq!(pauses(&h.ui(UiCommand::Disconnect)), 1);
}

#[test]
fn a_player_with_nothing_open_is_left_alone() {
    let mut h = Harness::new();
    h.joined_with_player(empty_welcome());
    assert_eq!(player_cmds(&h.ui(UiCommand::Disconnect)), []);
}

/// "Leave my player alone" means that as well.
#[test]
fn a_player_left_alone_is_not_paused() {
    let mut h = playing();
    h.ui(UiCommand::SetCatchUp(sppy_sync::CatchUp::Off));
    assert_eq!(pauses(&h.ui(UiCommand::Disconnect)), 0);
}

/// Removed from the room, or not let back in after a lost connection.
#[test]
fn the_player_is_paused_when_the_room_is_over_for_me() {
    type End = fn(&mut Harness) -> Vec<Effect>;
    let kicked: End = |h| h.msg(ServerMsg::Closing { reason: CloseReason::Kicked });
    let refused: End = |h| {
        h.conn(ConnInput::Disconnected { reason: "reset".into() });
        h.conn(ConnInput::Rejected { code: ErrorCode::BadToken, message: "m".into() })
    };
    let ended: End = |h| h.conn(ConnInput::Ended);
    let ends = [
        (kicked, ConnState::Idle),
        (refused, ConnState::Rejected(ErrorCode::BadToken)),
        (ended, ConnState::Idle),
    ];
    for (end, state) in ends {
        let mut h = playing();
        assert_eq!(pauses(&end(&mut h)), 1, "{state:?}");
        h.conn(ConnInput::Ended);
        h.event(PlayerEvent::Pause(true));
        assert_eq!(player_cmds(&h.later(250).input(Input::Tick)), [], "nothing starts it again");
        let snap = h.snap();
        assert_eq!(snap.connection, state);
        assert_eq!(snap.room, None, "the window offers to join a room again");
    }
}

/// The item before does not play on while everyone waits for the next one.
#[test]
fn the_player_is_paused_while_the_next_item_is_prepared() {
    let next = |item: Item, found: Located| {
        let mut h = playing();
        let id = item.item_id;
        h.msg(ServerMsg::Playlist { items: vec![file_item(1, Some(fp(1))), item] });
        let mut effects = h.msg(ServerMsg::Playback(playback(Some(id.0), 0, 0, true)));
        let epoch = h.m.epoch();
        effects.extend(h.input(Input::Located {
            item_id: id,
            purpose: Purpose::Current,
            found,
            epoch,
        }));
        (h, effects)
    };
    let two = || file_item(2, Some(fp(2)));
    let (mut h, effects) = next(two(), Located::default());
    assert_eq!(pauses(&effects), 1, "downloading: {effects:?}");
    // Downloaded, it is opened, and nothing pauses the player once more.
    let done = DownloadInput::Done { file_id: file_id(&two()) };
    assert_eq!(pauses(&h.input(Input::Download(done))), 0);

    let link = url_item(2, "https://unknown.invalid/v", OTHER);
    assert_eq!(pauses(&next(link, Located::default()).1), 1, "asking about a link");

    let mut broken = two();
    broken.source = Source::File { file_id: FileId("../x".into()) };
    assert_eq!(pauses(&next(broken, Located::default()).1), 1, "not to be played");

    let cached = Located { cached: Some("/cache/2".into()), ..Located::default() };
    assert_eq!(pauses(&next(two(), cached).1), 0, "opened at once");
}

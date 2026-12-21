//! The player's life: started once connected, restarted after a crash, closed by the user.

mod support;

use sppy_client_machine::api::{UiCommand, UiEvent};
use sppy_client_machine::io::{ConnInput, Effect, PlayerInput};
use sppy_player_types::PlayerCmd;
use sppy_proto::*;
use support::*;

fn launches(effects: &[Effect]) -> usize {
    effects.iter().filter(|e| matches!(e, Effect::LaunchPlayer)).count()
}

fn closed_statuses(effects: &[Effect]) -> Vec<ItemId> {
    sent(effects)
        .into_iter()
        .filter_map(|m| match m {
            ClientMsg::SetStatus { item_id, status: MediaStatus::PlayerClosed } => Some(item_id),
            _ => None,
        })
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
    assert_eq!(closed_statuses(&effects), [ItemId(1)]);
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
    assert_eq!(closed_statuses(&first), [ItemId(1)]);
    let same = h.msg(ServerMsg::Playback(playback(Some(1), 5_000, 0, true)));
    assert_eq!(closed_statuses(&same), []);
    let next = h.msg(ServerMsg::Playback(playback(Some(2), 0, 0, true)));
    assert_eq!(closed_statuses(&next), [ItemId(2)]);
    // A reconnect is a new participant on the server: the player is tried again, and if it
    // still cannot start, the room is told again.
    let again = h.conn(ConnInput::Connected {
        welcome: welcome(vec![file_item(2, None)], playback(Some(2), 0, 0, true)),
        resumed: true,
    });
    assert_eq!(launches(&again), 1);
    let failed = h.player(PlayerInput::LaunchFailed { not_installed: None, message: "x".into() });
    assert_eq!(closed_statuses(&failed), [ItemId(2)]);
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
    assert_eq!(closed_statuses(&again), [ItemId(1)]);
    assert_eq!(launches(&h.ui(UiCommand::OpenPlayer)), 1);
}

#[test]
fn a_crash_restarts_the_player() {
    let mut h = Harness::new();
    h.joined_with_player(empty_welcome());
    let effects = h.player(PlayerInput::Gone { code: Some(139) });
    assert_eq!(launches(&effects), 1);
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

#[test]
fn chat_and_notices_show_only_in_an_open_player() {
    let mut h = Harness::new();
    h.connected(empty_welcome());
    let chat = |text: &str| {
        ServerMsg::Event(Event::Chat(ChatMessage {
            from: OTHER,
            nickname: "bob".into(),
            text: text.into(),
            at_server_ms: 0,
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
        at_server_ms: 0,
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

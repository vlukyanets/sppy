//! Keeping the loaded item in step with the room, and taking the user's own actions to it.

mod support;

use sppy_client_machine::api::{UiCommand, UiEvent, UndoSeek};
use sppy_client_machine::io::{
    ConnInput, Effect, Input, Located, MachineSettings, PlayerInput, Purpose,
};
use sppy_player_types::{PlayerCmd, PlayerEvent};
use sppy_proto::*;
use sppy_sync::CatchUp;
use support::*;

/// The room plays item 1 from 0 since t = 1000 (server time = local time); my player has
/// it loaded from the cache, started with the room, at 0.
fn in_step_with(settings: MachineSettings) -> Harness {
    let mut h = loaded(settings);
    let effects = h.input(Input::Tick);
    assert!(player_cmds(&effects).contains(&PlayerCmd::Play), "{effects:?}");
    h.event(PlayerEvent::Pause(false));
    h
}

/// The same, up to the file being loaded in the (paused) player.
fn loaded(settings: MachineSettings) -> Harness {
    let mut h = Harness::with(settings);
    h.input(Input::LocalScanned { files: 0 });
    h.joined_with_player(welcome(
        vec![file_item(1, Some(fp(1)))],
        playback(Some(1), 0, 1_000, false),
    ));
    let located = Located { cached: Some("/cache/x".into()), ..Located::default() };
    h.input(Input::Located {
        item_id: ItemId(1),
        purpose: Purpose::Current,
        found: located,
        epoch: h.m.epoch(),
    });
    h.event(PlayerEvent::FileLoaded { duration_ms: Some(600_000), title: None });
    h
}

fn in_step() -> Harness {
    in_step_with(settings())
}

/// Let time pass with the player reporting where the room is, minus `behind_ms`.
fn report(h: &mut Harness, later_ms: u64, behind_ms: u64) -> Vec<Effect> {
    h.later(later_ms);
    let room = h.now - 1_000;
    let mut effects = h.event(PlayerEvent::TimePos(room.saturating_sub(behind_ms)));
    effects.extend(h.input(Input::Tick));
    effects
}

fn speeds(effects: &[Effect]) -> Vec<f64> {
    player_cmds(effects)
        .into_iter()
        .filter_map(|c| match c {
            PlayerCmd::SetSpeed(s) => Some(s),
            _ => None,
        })
        .collect()
}

fn seeks(effects: &[Effect]) -> Vec<u64> {
    player_cmds(effects)
        .into_iter()
        .filter_map(|c| match c {
            PlayerCmd::Seek(p) => Some(p),
            _ => None,
        })
        .collect()
}

fn room_requests(effects: &[Effect]) -> Vec<ClientMsg> {
    sent(effects)
        .into_iter()
        .filter(|m| {
            matches!(
                m,
                ClientMsg::Command { action: Action::Play { .. }, .. }
                    | ClientMsg::Command { action: Action::Pause { .. }, .. }
                    | ClientMsg::Command { action: Action::Seek { .. }, .. }
            )
        })
        .collect()
}

#[test]
fn a_lagging_player_is_sped_up() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    let effects = report(&mut h, 500, 600);
    assert!(speeds(&effects).iter().any(|s| *s > 1.0), "{effects:?}");
}

#[test]
fn catch_up_off_neither_follows_nor_steers() {
    let mut h = in_step();
    h.ui(UiCommand::SetCatchUp(CatchUp::Off));
    report(&mut h, 1_500, 0);
    assert_eq!(player_cmds(&report(&mut h, 500, 5_000)), []);
    assert_eq!(room_requests(&h.event(PlayerEvent::Pause(true))), []);
}

/// In step, but the player runs a little faster to catch up.
fn sped_up() -> Harness {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    let speed = speeds(&report(&mut h, 500, 600))[0];
    h.event(PlayerEvent::Speed(speed));
    h
}

/// Left alone in the middle of a correction, it would run at that speed for ever.
#[test]
fn left_alone_the_player_gets_the_speed_of_the_room_back_at_once() {
    let mut h = sped_up();
    assert_eq!(speeds(&h.ui(UiCommand::SetCatchUp(CatchUp::Off))), [1.0]);
    // From then on its speed is the user's.
    h.event(PlayerEvent::Speed(1.5));
    assert_eq!(player_cmds(&report(&mut h, 500, 600)), []);
}

/// Not when the buffering is over: the user may have set a speed of their own by then.
#[test]
fn left_alone_while_buffering_the_player_keeps_the_speed_set_after_it() {
    let mut h = sped_up();
    h.event(PlayerEvent::Buffering(true));
    assert_eq!(speeds(&h.ui(UiCommand::SetCatchUp(CatchUp::Off))), [1.0]);
    h.event(PlayerEvent::Speed(1.5));
    h.later(1_000).event(PlayerEvent::Buffering(false));
    assert_eq!(player_cmds(&h.later(250).input(Input::Tick)), []);
}

/// Players keep their speed from one item to the next.
#[test]
fn left_alone_while_the_next_item_loads_the_player_gets_the_speed_of_the_room_back() {
    let mut h = sped_up();
    let items = vec![file_item(1, Some(fp(1))), file_item(2, Some(fp(2)))];
    h.msg(ServerMsg::Playlist { items });
    h.msg(ServerMsg::Playback(playback(Some(2), 0, h.now, false)));
    h.input(Input::Located {
        item_id: ItemId(2),
        purpose: Purpose::Current,
        found: Located { cached: Some("/cache/y".into()), ..Located::default() },
        epoch: h.m.epoch(),
    });
    assert_eq!(speeds(&h.ui(UiCommand::SetCatchUp(CatchUp::Off))), [1.0]);
}

#[test]
fn a_user_pause_goes_to_the_room_with_the_room_position() {
    let mut h = in_step_with(MachineSettings { offset_ms: 2_000, ..settings() });
    h.later(3_000);
    h.event(PlayerEvent::TimePos(9_000));
    let effects = h.event(PlayerEvent::Pause(true));
    assert_eq!(
        room_requests(&effects),
        [ClientMsg::command_in(RunId(1), 1, Action::Pause { position_ms: Some(7_000) })]
    );
}

#[test]
fn our_own_seek_is_not_sent_back() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    let effects = h.msg(ServerMsg::Playback(playback(Some(1), 60_000, h.now, false)));
    let target = seeks(&effects)[0];
    assert_eq!(room_requests(&h.event(PlayerEvent::Seeked { position_ms: target })), []);
}

#[test]
fn a_seek_by_the_user_goes_to_the_room() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    let effects = h.event(PlayerEvent::Seeked { position_ms: 60_000 });
    assert_eq!(
        room_requests(&effects),
        [ClientMsg::command_in(RunId(1), 1, Action::Seek { position_ms: 60_000 })]
    );
}

#[test]
fn a_held_seek_key_reaches_the_room_four_times_a_second() {
    let mut h = in_step();
    let mut asked = Vec::new();
    asked.extend(room_requests(&h.ui(UiCommand::Seek(10_000))));
    asked.extend(room_requests(&h.later(50).ui(UiCommand::Seek(11_000))));
    asked.extend(room_requests(&h.later(50).ui(UiCommand::Seek(12_000))));
    assert_eq!(asked, [ClientMsg::command_in(RunId(1), 1, Action::Seek { position_ms: 10_000 })]);
    let later = room_requests(&h.later(200).input(Input::Tick));
    assert_eq!(later, [ClientMsg::command_in(RunId(1), 2, Action::Seek { position_ms: 12_000 })]);
}

#[test]
fn play_while_waiting_for_a_negative_offset_does_not_move_the_room() {
    let mut h = loaded(MachineSettings { offset_ms: -60_000, ..settings() });
    // The room is 2 s in: my player waits, paused at the start, for 58 s more.
    h.later(2_000).input(Input::Tick);
    assert_eq!(room_requests(&h.event(PlayerEvent::Pause(false))), []);
}

#[test]
fn resuming_does_not_jump_ahead_by_the_pause() {
    let mut h = in_step();
    report(&mut h, 4_000, 0);
    let pause = h.event(PlayerEvent::Pause(true));
    assert_eq!(
        room_requests(&pause),
        [ClientMsg::command_in(RunId(1), 1, Action::Pause { position_ms: Some(4_000) })]
    );
    h.later(10_000);
    let play = h.event(PlayerEvent::Pause(false));
    assert_eq!(
        room_requests(&play),
        [ClientMsg::command_in(RunId(1), 2, Action::Play { position_ms: Some(4_000) })]
    );
}

#[test]
fn a_foreign_jump_is_given_time_to_land() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    h.later(250);
    // The player jumped by itself; its Seeked has not come yet.
    h.event(PlayerEvent::TimePos(40_000));
    assert_eq!(player_cmds(&h.input(Input::Tick)), []);
    assert_eq!(player_cmds(&h.later(1_000).input(Input::Tick)), []);
}

#[test]
fn the_player_is_left_alone_until_the_room_answers() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    h.event(PlayerEvent::Pause(true));
    // The room still plays: the player would be started again, but the room has not answered.
    assert_eq!(player_cmds(&h.later(250).input(Input::Tick)), []);
    // The room answers, paused somewhere else (another pause got there first): the
    // player follows the room again.
    let mut answer = playback(Some(1), 30_000, h.now, true);
    answer.cause = Some(Cause { participant_id: ME, req_id: 1 });
    assert_eq!(seeks(&h.msg(ServerMsg::Playback(answer))), [30_000]);
}

/// The server is there, only this request came to nothing.
#[test]
fn an_unanswered_request_stops_holding_the_player_after_two_seconds() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    h.event(PlayerEvent::Pause(true));
    h.msg(ServerMsg::Room(room()));
    assert_eq!(player_cmds(&h.later(1_900).input(Input::Tick)), []);
    assert!(player_cmds(&h.later(200).input(Input::Tick)).contains(&PlayerCmd::Play));
}

fn drifts(effects: &[Effect]) -> Vec<i64> {
    telemetry(effects).into_iter().flatten().filter_map(|t| t.drift_ms).collect()
}

#[test]
fn drift_is_reported_at_most_once_a_second() {
    let mut h = in_step();
    let mut n = 0;
    for i in 0..8 {
        n += drifts(&report(&mut h, 250, i)).len();
    }
    assert_eq!(n, 2);
}

#[test]
fn a_new_connection_is_told_how_the_item_arrives() {
    let mut h = in_step();
    h.conn(ConnInput::Disconnected { reason: "x".into() });
    assert_eq!(telemetry(&report(&mut h, 1_500, 0)), [], "nobody to tell");
    let back = welcome(vec![file_item(1, Some(fp(1)))], playback(Some(1), 0, 1_000, false));
    let effects = h.conn(ConnInput::Connected { welcome: back, resumed: true });
    let told: Vec<_> = telemetry(&effects).into_iter().flatten().map(|t| t.delivery).collect();
    assert_eq!(told, [Delivery::Local]);
}

#[test]
fn a_seek_by_someone_can_be_undone_for_thirty_seconds() {
    let mut h = in_step();
    h.msg(ServerMsg::Event(Event::Notice {
        actor: Some(OTHER),
        action: NoticeAction::Seeked { from_ms: 5_000, to_ms: 90_000 },
    }));
    assert_eq!(
        h.snap().undo_seek,
        Some(UndoSeek { item_id: ItemId(1), back_to_ms: 5_000, to_ms: 90_000, by: "bob".into() })
    );
    h.later(30_001).input(Input::Tick);
    assert_eq!(h.snap().undo_seek, None);
}

/// The jump was in the start before: there is nothing to take back in this one.
#[test]
fn an_undo_is_not_offered_once_the_item_starts_again() {
    let mut h = in_step();
    h.msg(ServerMsg::Event(Event::Notice {
        actor: Some(OTHER),
        action: NoticeAction::Seeked { from_ms: 5_000, to_ms: 90_000 },
    }));
    let again = PlaybackState { run: RunId(9), ..playback(Some(1), 0, h.now, true) };
    h.msg(ServerMsg::Playback(again));
    assert_eq!(h.snap().undo_seek, None);
}

#[test]
fn my_own_undo_is_not_offered_back() {
    let mut h = in_step();
    h.msg(ServerMsg::Event(Event::Notice {
        actor: Some(OTHER),
        action: NoticeAction::Seeked { from_ms: 5_000, to_ms: 90_000 },
    }));
    let effects = h.ui(UiCommand::UndoSeek);
    assert_eq!(
        room_requests(&effects),
        [ClientMsg::command_in(RunId(1), 1, Action::Seek { position_ms: 5_000 })]
    );
    h.msg(ServerMsg::Event(Event::Notice {
        actor: Some(ME),
        action: NoticeAction::Seeked { from_ms: 90_000, to_ms: 5_000 },
    }));
    assert_eq!(h.snap().undo_seek, None);
}

#[test]
fn a_speed_change_by_the_user_is_reverted() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    let effects = h.event(PlayerEvent::Speed(2.0));
    assert_eq!(speeds(&effects), [1.0]);
    assert_eq!(room_requests(&effects), []);
}

#[test]
fn a_failed_command_does_not_swallow_the_users_own_action() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    // The room pauses; my player is told to right away, not on the next tick (up to 250 ms
    // off, a lag it then has to catch up), but the command fails.
    let effects = h.msg(ServerMsg::Playback(playback(Some(1), 1_500, h.now, true)));
    assert!(player_cmds(&effects).contains(&PlayerCmd::Pause), "{effects:?}");
    h.player(PlayerInput::CommandFailed {
        cmd: PlayerCmd::Pause,
        timed_out: false,
        message: "ipc".into(),
    });
    // Then the user pauses by hand: that is theirs, not the echo of a command that never ran.
    h.msg(ServerMsg::Playback(playback(Some(1), 1_750, h.now, false)));
    let effects = h.later(10).event(PlayerEvent::Pause(true));
    assert_eq!(room_requests(&effects).len(), 1, "{effects:?}");
}

#[test]
fn a_seeked_from_a_killed_player_is_ignored() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    h.player(PlayerInput::CommandFailed {
        cmd: PlayerCmd::Play,
        timed_out: true,
        message: "x".into(),
    });
    assert_eq!(room_requests(&h.event(PlayerEvent::Seeked { position_ms: 99_000 })), []);
}

#[test]
fn the_snapshot_shows_the_players_position() {
    let mut h = in_step();
    h.later(2_000);
    h.event(PlayerEvent::TimePos(2_000));
    assert_eq!(h.later(500).snap().player_position_ms, Some(2_500));
}

#[test]
fn playing_while_the_room_waits_says_why() {
    let mut h = in_step();
    let mut held = playback(Some(1), 0, h.now, false);
    held.stage = Stage::Waiting(Wait {
        reason: WaitReason::ItemStart,
        waiting_for: vec![OTHER],
        then_play: true,
    });
    h.msg(ServerMsg::Playback(held));
    h.event(PlayerEvent::Pause(true));
    let effects = h.later(2_500).event(PlayerEvent::Pause(false));
    assert!(
        player_cmds(&effects)
            .iter()
            .any(|c| matches!(c, PlayerCmd::Osd { text, .. } if text.contains("bob"))),
        "{effects:?}"
    );
}

#[test]
fn leaving_the_server_forgets_the_undo() {
    let mut h = in_step();
    h.msg(ServerMsg::Event(Event::Notice {
        actor: Some(OTHER),
        action: NoticeAction::Seeked { from_ms: 5_000, to_ms: 90_000 },
    }));
    h.ui(UiCommand::Disconnect);
    assert_eq!(h.snap().undo_seek, None);
}

const NOT_MINE: &str = "Only those who control the room can do that";

/// In step with a room only its host (not me) controls.
fn in_step_without_control() -> Harness {
    let mut h = in_step();
    h.msg(ServerMsg::Room(RoomState { control_mode: ControlMode::HostOnly, ..room() }));
    report(&mut h, 2_500, 0);
    h
}

fn says_why(effects: &[Effect]) -> bool {
    player_cmds(effects)
        .iter()
        .any(|c| matches!(c, PlayerCmd::Osd { text, .. } if text == NOT_MINE))
}

#[test]
fn without_control_my_pause_is_taken_back_at_once() {
    let mut h = in_step_without_control();
    let effects = h.event(PlayerEvent::Pause(true));
    assert_eq!(room_requests(&effects), []);
    assert!(player_cmds(&effects).contains(&PlayerCmd::Play), "{effects:?}");
    assert!(says_why(&effects));
    assert!(
        emitted(&effects).contains(&UiEvent::Error(NOT_MINE.into())),
        "not every player shows text"
    );
}

#[test]
fn without_control_my_seek_is_taken_back_at_once() {
    let mut h = in_step_without_control();
    let here = h.now - 1_000;
    let effects = h.event(PlayerEvent::Seeked { position_ms: here + 60_000 });
    assert_eq!(room_requests(&effects), []);
    assert!(matches!(seeks(&effects)[..], [to] if to.abs_diff(here) < 1_000), "{effects:?}");
    assert!(says_why(&effects));
    // A seek key held down: said once, not on each step.
    h.event(PlayerEvent::Seeked { position_ms: here });
    let again = h.later(30).event(PlayerEvent::Seeked { position_ms: here + 70_000 });
    assert!(!says_why(&again));
}

#[test]
fn without_control_my_play_is_taken_back_at_once() {
    let mut h = in_step_without_control();
    let now = h.now;
    h.msg(ServerMsg::Playback(playback(Some(1), now - 1_000, now, true)));
    h.event(PlayerEvent::Pause(true));
    let effects = h.later(2_500).event(PlayerEvent::Pause(false));
    assert_eq!(room_requests(&effects), []);
    assert!(player_cmds(&effects).contains(&PlayerCmd::Pause), "{effects:?}");
    assert!(says_why(&effects));
}

/// Control was taken from me while a held seek waited its turn.
#[test]
fn a_held_seek_is_dropped_with_the_right_to_it() {
    let mut h = in_step();
    report(&mut h, 2_500, 0);
    h.event(PlayerEvent::Seeked { position_ms: 60_000 });
    h.later(50).event(PlayerEvent::Seeked { position_ms: 70_000 });
    h.msg(ServerMsg::Room(RoomState { control_mode: ControlMode::HostOnly, ..room() }));
    assert_eq!(room_requests(&h.later(500).input(Input::Tick)), []);
}

/// The room stops for those who lag. That is no way for a guest without control to
/// move it: their player is taken back like any other, and the jump is not told as a lag.
#[test]
fn a_guest_without_control_cannot_pass_a_seek_off_as_a_lag() {
    let mut h = in_step();
    let lag_policy = LagPolicy::FollowSlowest;
    h.msg(ServerMsg::Room(RoomState { control_mode: ControlMode::HostOnly, lag_policy, ..room() }));
    h.later(19_000);
    h.event(PlayerEvent::TimePos(h.now - 1_000));
    report(&mut h, 2_500, 0);
    report(&mut h, 1_500, 0);
    h.later(1_100);
    let here = h.now - 1_000;
    let effects = h.event(PlayerEvent::Seeked { position_ms: here - 10_000 });
    assert_eq!(seeks(&effects).len(), 1, "taken back at once: {effects:?}");
    assert!(drifts(&effects).iter().all(|d| *d > -1_000), "{:?}", drifts(&effects));
}

/// The drift the next ping would tell.
fn told_last(effects: &[Effect]) -> Option<Option<i64>> {
    telemetry(effects).last().map(|t| t.as_ref().and_then(|t| t.drift_ms))
}

/// A lag measured before a jump says nothing of the place after it: told after it, the
/// room would stop there for nothing.
#[test]
fn a_jump_forgets_the_drift_measured_before_it() {
    let lagging = |behind_ms| {
        let mut h = in_step();
        let lag_policy = LagPolicy::FollowSlowest;
        h.msg(ServerMsg::Room(RoomState { lag_policy, ..room() }));
        report(&mut h, 2_500, 0);
        assert_eq!(drifts(&report(&mut h, 1_500, behind_ms)), [-(behind_ms as i64)]);
        h
    };
    let mut h = lagging(1_300);
    let effects = h.later(100).event(PlayerEvent::Seeked { position_ms: 60_000 });
    assert_eq!(room_requests(&effects).len(), 1);
    assert_eq!(told_last(&effects), Some(None), "my own jump");

    let mut h = lagging(300);
    let at = h.later(100).now;
    let effects = h.msg(ServerMsg::Playback(playback(Some(1), at - 1_000, at, false)));
    assert!(seeks(&effects).is_empty());
    assert_eq!(told_last(&effects), Some(None), "a jump of the room");
}

#[test]
fn a_correcting_seek_takes_its_drift_with_it() {
    let mut h = in_step();
    report(&mut h, 2_500, 0);
    report(&mut h, 1_500, 1_400);
    let effects = report(&mut h, 1_500, 2_800);
    assert_eq!(seeks(&effects).len(), 1, "{effects:?}");
    assert!(drifts(&effects).is_empty(), "over before a ping could tell it");
}

/// In step and playing, my player opened the next item, whose room is at `next`: mpv plays
/// on through a load, and reports no `pause` as nothing changed.
fn next_item_opened_while_playing(next: impl FnOnce(u64) -> PlaybackState) -> Harness {
    let mut h = in_step();
    report(&mut h, 2_500, 0);
    let items = vec![file_item(1, Some(fp(1))), file_item(2, Some(fp(2)))];
    h.msg(ServerMsg::Playlist { items });
    let next = next(h.now);
    h.msg(ServerMsg::Playback(next));
    h.input(Input::Located {
        item_id: ItemId(2),
        purpose: Purpose::Current,
        found: Located { cached: Some("/cache/y".into()), ..Located::default() },
        epoch: h.m.epoch(),
    });
    h.event(PlayerEvent::FileLoaded { duration_ms: Some(600_000), title: None });
    h
}

#[test]
fn a_player_that_plays_on_into_the_next_item_is_paused_while_the_room_waits() {
    let wait = Wait { reason: WaitReason::ItemStart, waiting_for: vec![OTHER], then_play: true };
    let mut h = next_item_opened_while_playing(|now| PlaybackState {
        stage: Stage::Waiting(wait),
        ..playback(Some(2), 0, now, false)
    });
    h.later(250).event(PlayerEvent::TimePos(250));
    let effects = h.input(Input::Tick);
    assert_eq!(player_cmds(&effects), [PlayerCmd::Pause]);
}

#[test]
fn a_player_that_plays_on_into_the_next_item_is_left_alone_once_in_step() {
    let mut h = next_item_opened_while_playing(|now| playback(Some(2), 0, now, false));
    for i in 1..=40 {
        h.later(250).event(PlayerEvent::TimePos(i * 250));
        assert_eq!(player_cmds(&h.input(Input::Tick)), [], "after {} ms", i * 250);
    }
}

/// The pause is reported while the next item is not in the player's hands yet.
#[test]
fn a_pause_between_two_items_is_known_in_the_next_one() {
    let mut h = in_step();
    report(&mut h, 2_500, 0);
    let items = vec![file_item(1, Some(fp(1))), file_item(2, Some(fp(2)))];
    h.msg(ServerMsg::Playlist { items });
    h.msg(ServerMsg::Playback(playback(Some(2), 0, h.now, false)));
    h.event(PlayerEvent::Pause(true));
    h.input(Input::Located {
        item_id: ItemId(2),
        purpose: Purpose::Current,
        found: Located { cached: Some("/cache/y".into()), ..Located::default() },
        epoch: h.m.epoch(),
    });
    h.event(PlayerEvent::FileLoaded { duration_ms: Some(600_000), title: None });
    assert_eq!(player_cmds(&h.input(Input::Tick)), [PlayerCmd::Play]);
}

/// VLC opens every item paused and at normal speed, and says so: the speed it was last told
/// is not the one it runs at.
#[test]
fn a_player_that_opens_the_next_item_at_normal_speed_gets_the_rooms_again() {
    let room = |id, now| PlaybackState { speed: 1.25, ..playback(Some(id), 0, now, false) };
    let mut h = in_step_with(MachineSettings { catch_up: sppy_sync::CatchUp::Jumps, ..settings() });
    let now = h.now;
    let mut effects = h.msg(ServerMsg::Playback(PlaybackState {
        speed: 1.25,
        ..playback(Some(1), now, now, false)
    }));
    for _ in 0..20 {
        effects.extend(h.later(250).input(Input::Tick));
    }
    assert_eq!(speeds(&effects).last(), Some(&1.25), "{effects:?}");
    h.event(PlayerEvent::Speed(1.25));

    let now = h.now;
    h.msg(ServerMsg::Playlist {
        items: vec![
            url_item(1, "https://example.invalid/a.mkv", ME),
            url_item(2, "https://example.invalid/b.mkv", ME),
        ],
    });
    h.msg(ServerMsg::Playback(room(2, now)));
    h.event(PlayerEvent::Pause(true));
    h.event(PlayerEvent::Speed(1.0));
    h.event(PlayerEvent::FileLoaded { duration_ms: Some(600_000), title: None });
    assert_eq!(
        player_cmds(&h.input(Input::Tick)),
        [PlayerCmd::SetSpeed(1.25), PlayerCmd::Play],
        "before it plays, or it falls behind at once"
    );
}

/// Where a seek lands says how long it took only if the room played on meanwhile.
#[test]
fn a_seek_landing_after_the_room_jumped_does_not_change_the_next_one() {
    let mut h = in_step();
    report(&mut h, 2_500, 0);
    let effects = h.msg(ServerMsg::Playback(playback(Some(1), 60_000, h.now, false)));
    assert_eq!(seeks(&effects), [60_000]);
    // The room jumps on before that seek lands.
    h.later(100);
    let jumped_at = h.now;
    h.msg(ServerMsg::Playback(playback(Some(1), 200_000, jumped_at, false)));
    h.later(100).event(PlayerEvent::Seeked { position_ms: 60_000 });
    let mut effects = Vec::new();
    while seeks(&effects).is_empty() {
        effects = h.later(250).input(Input::Tick);
        assert!(h.now < 20_000, "never follows the room");
    }
    let room = 200_000 + h.now - jumped_at;
    assert_eq!(seeks(&effects), [room], "straight to where the room is");
}

/// The room went on to `room_ms`, past the 600 s of my copy; my player was sent after it
/// and stopped at `lands_ms`, the last picture it has.
fn sent_past_the_end(room_ms: u64, paused: bool, lands_ms: u64) -> (Harness, Vec<Effect>) {
    let mut h = in_step();
    report(&mut h, 2_500, 0);
    let effects = h.msg(ServerMsg::Playback(playback(Some(1), room_ms, h.now, paused)));
    assert_eq!(seeks(&effects).len(), 1, "{effects:?}");
    if paused {
        h.event(PlayerEvent::Pause(true));
    }
    let effects = h.later(100).event(PlayerEvent::Seeked { position_ms: lands_ms });
    (h, effects)
}

#[test]
fn a_shorter_copy_does_not_take_the_room_back_to_its_end() {
    let (_, effects) = sent_past_the_end(700_000, true, 600_000);
    assert_eq!(room_requests(&effects), []);
}

/// The sound may go on for seconds after the last picture: that is where mpv stops, and it
/// does not say that this is the end when it is paused.
#[test]
fn a_paused_player_stays_at_the_last_picture_of_a_shorter_copy() {
    let (mut h, mut effects) = sent_past_the_end(700_000, true, 597_000);
    for _ in 0..40 {
        effects.extend(h.later(250).input(Input::Tick));
    }
    assert_eq!((room_requests(&effects), player_cmds(&effects)), (vec![], vec![]));
}

#[test]
fn a_player_at_the_end_of_a_shorter_copy_waits_there_until_the_room_comes_back() {
    let (mut h, mut effects) = sent_past_the_end(700_000, false, 597_000);
    effects.extend(h.event(PlayerEvent::Eof));
    for _ in 0..40 {
        effects.extend(h.later(250).input(Input::Tick));
    }
    assert_eq!((room_requests(&effects), player_cmds(&effects)), (vec![], vec![]));
    assert_eq!(h.snap().player_position_ms, Some(597_000));
    let effects = h.msg(ServerMsg::Playback(playback(Some(1), 100_000, h.now, false)));
    assert_eq!(seeks(&effects), [100_000], "as if it had never been past the end");
}

/// A live stream grows after it was opened: the length it had then is not its end.
#[test]
fn a_stream_that_plays_on_past_its_length_is_still_kept_in_step() {
    let mut h = in_step();
    for _ in 0..1_300 {
        assert_eq!(player_cmds(&report(&mut h, 500, 0)), []);
    }
    let effects = report(&mut h, 500, 5_000);
    let effects = [effects, h.later(2_000).input(Input::Tick)].concat();
    assert_eq!(seeks(&effects).len(), 1, "{effects:?}");
    let room = h.now - 1_000;
    let effects = h.event(PlayerEvent::Seeked { position_ms: room - 100_000 });
    assert_eq!(room_requests(&effects).len(), 1, "a jump of the user's");
}

/// The room must not take the length of its first window for that of the stream. But a
/// player may stand at the end of a copy that is a little longer than it says, or be ahead
/// of the room.
#[test]
fn a_length_is_told_until_my_player_plays_well_past_it() {
    let mut h = in_step();
    let mut effects = Vec::new();
    for _ in 0..1_204 {
        effects.extend(report(&mut h, 500, 0));
    }
    assert!(reports(&effects).iter().all(|r| r.duration_ms.is_some()), "after 602 s of 600");
    for _ in 0..16 {
        effects.extend(report(&mut h, 500, 0));
    }
    assert_eq!(reports(&effects).last().map(|r| r.duration_ms), Some(None), "after 610 s of 600");
}

/// The room goes on to the next item 10 s past the length it knows.
#[test]
fn a_length_my_player_plays_past_is_withdrawn_in_time_behind_the_room_too() {
    let mut h = loaded(MachineSettings { offset_ms: -6_000, ..settings() });
    let mut effects = Vec::new();
    for i in 0..1_216 {
        if i == 13 {
            h.event(PlayerEvent::Pause(false));
        }
        effects.extend(report(&mut h, 500, 6_000));
    }
    assert_eq!(reports(&effects).last().map(|r| r.duration_ms), Some(None), "after 608 s of 600");
}

/// My player reached the end of the item with the room.
fn at_the_end() -> Harness {
    let mut h = in_step();
    h.later(599_000);
    h.event(PlayerEvent::TimePos(600_000));
    assert_eq!(statuses(&h.event(PlayerEvent::Eof)), [PlayerReport::Ended]);
    h
}

/// The player does not move, so it reports no other end.
#[test]
fn a_player_already_at_the_end_has_ended_in_a_run_that_starts_there() {
    let mut h = at_the_end();
    let at_end = PlaybackState { run: RunId(9), ..playback(Some(1), 600_000, h.now, false) };
    let mut effects = h.msg(ServerMsg::Playback(at_end));
    for _ in 0..8 {
        effects.extend(h.later(250).input(Input::Tick));
    }
    assert!(seeks(&effects).is_empty(), "{effects:?}");
    assert_eq!(statuses(&effects), [PlayerReport::Ended]);
}

#[test]
fn a_player_still_at_the_end_has_not_ended_in_a_run_that_starts_over() {
    let mut h = at_the_end();
    let over = PlaybackState { run: RunId(9), ..playback(Some(1), 0, h.now, false) };
    let mut effects = h.msg(ServerMsg::Playback(over));
    effects.extend(h.later(250).input(Input::Tick));
    effects.extend(h.event(PlayerEvent::Seeked { position_ms: 0 }));
    assert_eq!(statuses(&effects), [PlayerReport::Ready]);
}

/// The same item starts again before a held seek had its turn: it was about the start before.
#[test]
fn a_held_seek_is_dropped_when_the_item_starts_again() {
    let mut h = in_step();
    report(&mut h, 2_500, 0);
    h.event(PlayerEvent::Seeked { position_ms: 60_000 });
    h.later(50).event(PlayerEvent::Seeked { position_ms: 70_000 });
    let again = PlaybackState { run: RunId(9), ..playback(Some(1), 0, h.now, false) };
    h.msg(ServerMsg::Playback(again));
    assert_eq!(room_requests(&h.later(500).input(Input::Tick)), []);
}

/// Pause in the window has no position: it is as good for the next item.
#[test]
fn only_a_request_with_a_position_is_about_a_run() {
    let mut h = in_step();
    let pause = ClientMsg::command(1, Action::Pause { position_ms: None });
    assert_eq!(room_requests(&h.ui(UiCommand::Pause)), [pause]);
    let seek = ClientMsg::command_in(RunId(1), 2, Action::Seek { position_ms: 5_000 });
    assert_eq!(room_requests(&h.ui(UiCommand::Seek(5_000))), [seek]);
}

/// The room, playing, stops for `waiting_for`, all of whom were ready; my player is
/// `behind_ms` behind it. What my client does at once.
fn stopped_for(waiting_for: Vec<ParticipantId>, behind_ms: u64) -> (Harness, Vec<Effect>) {
    let mut h = in_step();
    h.msg(ServerMsg::Room(waiting_room(PlayerReport::Ready)));
    let at = fall_behind(&mut h, behind_ms);
    let effects = h.msg(ServerMsg::Playback(stop(at, waiting_for)));
    (h, effects)
}

/// My player has been that far behind for a while. Where the room is.
fn fall_behind(h: &mut Harness, behind_ms: u64) -> u64 {
    h.later(18_000).event(PlayerEvent::TimePos(18_000 - behind_ms));
    h.later(2_000).event(PlayerEvent::TimePos(STOP - behind_ms));
    STOP
}

fn waiting_room(mine: PlayerReport) -> RoomState {
    let mut r = RoomState { lag_policy: LagPolicy::FollowSlowest, ..room() };
    r.participants[0].status = mine;
    r.participants[1].status = PlayerReport::Ready;
    r
}

fn stop(position_ms: u64, waiting_for: Vec<ParticipantId>) -> PlaybackState {
    let wait = Wait { reason: WaitReason::Stalled, waiting_for, then_play: true };
    PlaybackState { stage: Stage::Waiting(wait), ..playback(Some(1), position_ms, 0, false) }
}

/// Where the room of [`stopped_for`] stands.
const STOP: u64 = 20_000;

#[test]
fn a_laggard_plays_on_to_where_the_room_stopped() {
    let (mut h, effects) = stopped_for(vec![ME], 2_000);
    assert_eq!(player_cmds(&effects), []);
    assert_eq!(statuses(&effects), [PlayerReport::Stalled]);
    assert!(drifts(&effects).is_empty());
    assert_eq!(h.snap().laggards, [ME]);
    for behind in [1_500, 1_000, 500] {
        let mut effects = h.later(500).event(PlayerEvent::TimePos(STOP - behind));
        effects.extend(h.input(Input::Tick));
        assert_eq!(player_cmds(&effects), [], "{behind} ms before the stop");
        assert_eq!(statuses(&effects), []);
        assert!(drifts(&effects).is_empty(), "the room stands still: no drift to tell");
    }
    // There, without waiting for a tick.
    let effects = h.later(500).event(PlayerEvent::TimePos(STOP));
    assert_eq!(player_cmds(&effects), [PlayerCmd::Pause]);
    assert_eq!(statuses(&effects), [PlayerReport::Ready]);
}

/// Paused, a player may report a position a little before the one it was stopped at.
#[test]
fn a_laggard_that_is_there_does_not_start_again() {
    let (mut h, _) = stopped_for(vec![ME], 2_000);
    h.later(2_000).event(PlayerEvent::TimePos(STOP));
    h.event(PlayerEvent::Pause(true));
    h.event(PlayerEvent::TimePos(STOP - 40));
    for _ in 0..8 {
        let effects = h.later(250).input(Input::Tick);
        assert!(!player_cmds(&effects).contains(&PlayerCmd::Play), "{effects:?}");
        assert_eq!(statuses(&effects), []);
    }
}

#[test]
fn the_others_stand_still_while_a_laggard_plays_on() {
    let (h, effects) = stopped_for(vec![OTHER], 0);
    assert_eq!(player_cmds(&effects), [PlayerCmd::Pause]);
    assert_eq!(statuses(&effects), []);
    assert_eq!(h.snap().laggards, [OTHER]);
}

#[test]
fn a_laggard_too_far_behind_jumps() {
    let (_, effects) = stopped_for(vec![ME], MAX_WAITED_LAG_MS + 500);
    assert_eq!(player_cmds(&effects), [PlayerCmd::Pause, PlayerCmd::Seek(STOP)]);
    assert_eq!(statuses(&effects), []);
}

/// The wait for a player that really stalled is as with any other setting.
#[test]
fn a_player_that_ran_out_of_data_does_not_play_on() {
    let mut h = in_step();
    h.msg(ServerMsg::Room(waiting_room(PlayerReport::Stalled)));
    let at = fall_behind(&mut h, 5_000);
    let effects = h.msg(ServerMsg::Playback(stop(at, vec![ME])));
    assert!(player_cmds(&effects).contains(&PlayerCmd::Pause), "{effects:?}");
    assert_eq!(h.snap().laggards, []);
}

/// Buffering on the way, it goes on from there afterwards.
#[test]
fn a_laggard_that_buffers_on_the_way_still_plays_on() {
    let (mut h, _) = stopped_for(vec![ME], 2_000);
    let mut effects = h.later(500).event(PlayerEvent::Buffering(true));
    effects.extend(h.later(3_000).input(Input::Tick));
    effects.extend(h.event(PlayerEvent::Buffering(false)));
    effects.extend(h.later(250).input(Input::Tick));
    assert_eq!(player_cmds(&effects), []);
    assert_eq!(statuses(&effects), []);
    let effects = h.later(1_500).event(PlayerEvent::TimePos(STOP));
    assert_eq!(statuses(&effects), [PlayerReport::Ready]);
}

/// Started without them, say.
#[test]
fn a_laggard_left_behind_jumps_at_once() {
    let (mut h, _) = stopped_for(vec![ME], 4_000);
    h.later(1_000).event(PlayerEvent::TimePos(STOP - 3_000));
    let now = h.now;
    let effects = h.msg(ServerMsg::Playback(playback(Some(1), STOP, now, false)));
    assert_eq!(seeks(&effects).len(), 1, "{effects:?}");
    assert_eq!(statuses(&effects), [PlayerReport::Ready]);
    assert_eq!(h.snap().laggards, []);
}

#[test]
fn a_laggard_stands_with_the_room_once_it_is_paused() {
    let (mut h, _) = stopped_for(vec![ME], 4_000);
    let mut paused = stop(STOP, vec![ME]);
    if let Stage::Waiting(wait) = &mut paused.stage {
        wait.then_play = false;
    }
    let effects = h.later(500).msg(ServerMsg::Playback(paused));
    assert!(player_cmds(&effects).contains(&PlayerCmd::Pause), "{effects:?}");
    assert_eq!(statuses(&effects), [PlayerReport::Ready]);
}

#[test]
fn a_seek_during_the_stop_changes_what_is_left_to_play() {
    let (mut h, _) = stopped_for(vec![ME], 2_000);
    let effects = h.later(500).msg(ServerMsg::Playback(stop(STOP + 4_000, vec![ME])));
    assert_eq!(player_cmds(&effects), [], "5.5 s to play");
    let effects = h.later(500).msg(ServerMsg::Playback(stop(STOP + 60_000, vec![ME])));
    assert!(player_cmds(&effects).contains(&PlayerCmd::Pause), "too far: {effects:?}");
    assert_eq!(statuses(&effects), [PlayerReport::Ready]);
}

/// The host goes over to "They catch up".
#[test]
fn a_laggard_stops_playing_on_when_the_room_no_longer_works_that_way() {
    let (mut h, _) = stopped_for(vec![ME], 4_000);
    let r =
        RoomState { lag_policy: LagPolicy::CatchUpAlone, ..waiting_room(PlayerReport::Stalled) };
    h.msg(ServerMsg::Room(r));
    let effects = h.later(250).input(Input::Tick);
    assert_eq!(player_cmds(&effects), [PlayerCmd::Pause, PlayerCmd::Seek(STOP)]);
    assert_eq!(statuses(&effects), [PlayerReport::Ready]);
}

#[test]
fn a_laggard_plays_on_at_the_speed_of_the_room() {
    let (mut h, _) = stopped_for(vec![ME], 4_000);
    let mut faster = stop(STOP, vec![ME]);
    faster.speed = 2.0;
    let mut effects = h.msg(ServerMsg::Playback(faster));
    effects.extend(h.later(1_000).input(Input::Tick));
    assert_eq!(speeds(&effects), [2.0]);
}

/// Of two laggards, whoever is there is no longer said to be catching up.
#[test]
fn a_laggard_that_has_arrived_is_none_any_more() {
    let (mut h, _) = stopped_for(vec![ME, OTHER], 4_000);
    let with = |status| {
        let mut r = waiting_room(PlayerReport::Stalled);
        r.participants[1].status = status;
        ServerMsg::Room(r)
    };
    h.msg(with(PlayerReport::Stalled));
    assert_eq!(h.snap().laggards, [ME, OTHER]);
    h.msg(with(PlayerReport::Ready));
    assert_eq!(h.snap().laggards, [ME]);
}

/// Whoever the room no longer waits for is no longer said to be catching up.
#[test]
fn a_laggard_who_is_not_waited_for_any_more_is_none() {
    let (mut h, _) = stopped_for(vec![ME, OTHER], 4_000);
    h.msg(ServerMsg::Playback(stop(STOP, vec![ME])));
    assert_eq!(h.snap().laggards, [ME]);
}

#[test]
fn a_laggard_that_is_as_good_as_there_does_not_play_on() {
    let (_, effects) = stopped_for(vec![ME], 200);
    assert!(player_cmds(&effects).contains(&PlayerCmd::Pause), "{effects:?}");
    assert_eq!(statuses(&effects), []);
}

/// It is left where it is, and the room is not kept waiting for it.
#[test]
fn a_player_left_alone_during_the_stop_does_not_hold_the_room() {
    let (mut h, _) = stopped_for(vec![ME], 4_000);
    h.ui(UiCommand::SetCatchUp(CatchUp::Off));
    let effects = h.later(250).input(Input::Tick);
    assert_eq!(player_cmds(&effects), []);
    assert_eq!(statuses(&effects), [PlayerReport::Ready]);
}

/// The room would stop for a lag nobody is going to close.
#[test]
fn a_player_left_alone_takes_its_drift_back() {
    let mut h = in_step();
    report(&mut h, 2_500, 0);
    assert_eq!(drifts(&report(&mut h, 1_500, 1_300)), [-1_300]);
    h.ui(UiCommand::SetCatchUp(CatchUp::Off));
    assert_eq!(told_last(&h.later(250).input(Input::Tick)), Some(None));
}

/// My connection drops during a stop and is back `later_ms` after, with the room as given.
fn back_after(h: &mut Harness, later_ms: u64, room: RoomState, now: PlaybackState) -> Vec<Effect> {
    h.conn(ConnInput::Disconnected { reason: "gone".into() });
    h.later(later_ms);
    let welcome = Welcome { room, ..welcome(vec![file_item(1, Some(fp(1)))], now) };
    let mut effects = h.conn(ConnInput::Connected { welcome, resumed: true });
    effects.extend(h.input(Input::Tick));
    effects
}

/// The room went on while my connection was down.
#[test]
fn a_laggard_back_in_a_room_that_plays_jumps_to_it() {
    let (mut h, _) = stopped_for(vec![ME], 4_000);
    let plays = playback(Some(1), STOP, h.now, false);
    let effects = back_after(&mut h, 500, waiting_room(PlayerReport::Stalled), plays);
    assert_eq!(seeks(&effects).len(), 1, "{effects:?}");
    assert_eq!(statuses(&effects), [PlayerReport::Ready]);
    assert_eq!(h.snap().laggards, []);
}

#[test]
fn a_laggard_back_in_the_same_stop_plays_on() {
    let (mut h, _) = stopped_for(vec![ME], 4_000);
    let still = stop(STOP, vec![ME]);
    let effects = back_after(&mut h, 500, waiting_room(PlayerReport::Stalled), still);
    assert!(!player_cmds(&effects).contains(&PlayerCmd::Pause), "{effects:?}");
    assert!(seeks(&effects).is_empty());
    assert_eq!(statuses(&effects), [PlayerReport::Stalled]);
    assert_eq!(h.snap().laggards, [ME]);
}

#[test]
fn whoever_is_back_after_the_stop_sees_nobody_catching_up() {
    let (mut h, _) = stopped_for(vec![OTHER], 0);
    let plays = playback(Some(1), STOP, h.now, false);
    back_after(&mut h, 500, waiting_room(PlayerReport::Ready), plays);
    assert_eq!(h.snap().laggards, []);
}

/// The others stand further on: my pause must not take them back to me.
#[test]
fn a_laggards_own_pause_does_not_move_the_room() {
    let (mut h, _) = stopped_for(vec![ME], 4_000);
    let effects = h.later(1_000).event(PlayerEvent::Pause(true));
    let pause = ClientMsg::command(1, Action::Pause { position_ms: None });
    assert_eq!(room_requests(&effects), [pause]);
    let effects = h.later(100).event(PlayerEvent::Pause(false));
    let play = ClientMsg::command(2, Action::Play { position_ms: None });
    assert_eq!(room_requests(&effects), [play]);
}

/// Playing on from there would keep everyone waiting for what they have seen already.
#[test]
fn a_guest_without_control_who_jumps_back_during_the_stop_is_taken_to_it() {
    let (mut h, _) = stopped_for(vec![ME], 2_000);
    let r = waiting_room(PlayerReport::Stalled);
    h.msg(ServerMsg::Room(RoomState { control_mode: ControlMode::HostOnly, ..r }));
    let effects = h.later(500).event(PlayerEvent::Seeked { position_ms: STOP - 9_000 });
    assert_eq!(room_requests(&effects), []);
    assert_eq!(seeks(&effects), [STOP]);
    assert_eq!(statuses(&effects), [PlayerReport::Ready]);
}

/// Their pause is only undone: they still have a part to play.
#[test]
fn a_guest_without_control_who_pauses_during_the_stop_plays_on() {
    let (mut h, _) = stopped_for(vec![ME], 4_000);
    let r = waiting_room(PlayerReport::Stalled);
    h.msg(ServerMsg::Room(RoomState { control_mode: ControlMode::HostOnly, ..r }));
    let effects = h.later(500).event(PlayerEvent::Pause(true));
    assert!(player_cmds(&effects).contains(&PlayerCmd::Play), "{effects:?}");
    assert!(seeks(&effects).is_empty());
    assert_eq!(statuses(&effects), []);
}

/// Seconds of ticks with a player that reports nothing new; the commands it gets.
fn left_for(h: &mut Harness, seconds: u64) -> Vec<PlayerCmd> {
    let mut cmds = Vec::new();
    for _ in 0..seconds * 4 {
        cmds.extend(player_cmds(&h.later(250).input(Input::Tick)));
    }
    cmds
}

fn connection_lost(h: &mut Harness) -> Vec<Effect> {
    h.conn(ConnInput::Disconnected { reason: "reset".into() })
}

/// The room cannot be asked, and what is known of it gets old: the player is its user's.
#[test]
fn without_a_connection_the_player_does_what_its_user_says() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    connection_lost(&mut h);
    let effects = h.later(500).event(PlayerEvent::Pause(true));
    assert_eq!(room_requests(&effects), []);
    let told = |e: &PlayerCmd| matches!(e, PlayerCmd::Osd { text, .. } if text.contains("only"));
    assert!(player_cmds(&effects).iter().any(told), "{effects:?}");
    assert_eq!(left_for(&mut h, 10), []);
    h.event(PlayerEvent::Seeked { position_ms: 300_000 });
    h.event(PlayerEvent::Pause(false));
    assert_eq!(left_for(&mut h, 10), []);

    h.event(PlayerEvent::Pause(true));
    let playback = playback(Some(1), 0, 1_000, false);
    let welcome = welcome(vec![file_item(1, Some(fp(1)))], playback);
    h.conn(ConnInput::Connected { welcome, resumed: true });
    let cmds = left_for(&mut h, 1);
    assert!(cmds.contains(&PlayerCmd::Play), "with the room again: {cmds:?}");
    assert!(cmds.iter().any(|c| matches!(c, PlayerCmd::Seek(p) if *p < 60_000)), "{cmds:?}");
}

/// The connection was dead already, only nobody knew yet.
#[test]
fn a_pause_the_room_never_answered_holds_when_the_connection_is_lost() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    let effects = h.later(500).event(PlayerEvent::Pause(true));
    assert_eq!(room_requests(&effects).len(), 1);
    h.later(1_000);
    connection_lost(&mut h);
    assert_eq!(left_for(&mut h, 10), []);
}

/// Nobody has touched it: it plays on where the room should be.
#[test]
fn without_a_connection_the_player_plays_on_by_itself() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    connection_lost(&mut h);
    let effects = report(&mut h, 500, 600);
    assert!(speeds(&effects).iter().any(|s| *s > 1.0), "{effects:?}");
}

/// A connection that dies without a word is noticed only after 10 s of silence.
#[test]
fn a_pause_holds_while_the_server_says_nothing() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    h.later(500).event(PlayerEvent::Pause(true));
    assert_eq!(left_for(&mut h, 9), []);
    connection_lost(&mut h);
    assert!(!left_for(&mut h, 3).contains(&PlayerCmd::Play));
}

/// It would run at the speed it was catching up with until the connection is back.
#[test]
fn a_player_left_to_its_user_gets_the_speed_of_the_room_back() {
    let mut h = sped_up();
    connection_lost(&mut h);
    assert_eq!(speeds(&h.event(PlayerEvent::Pause(true))), [1.0]);
}

/// Nobody has touched what is opened anew: it is taken to where the room should be.
#[test]
fn a_file_opened_without_a_connection_starts_where_the_room_is() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    connection_lost(&mut h);
    h.later(500).event(PlayerEvent::Pause(true));
    let path = std::path::PathBuf::from("/my/film.mkv");
    h.ui(UiCommand::ChooseLocalFile { item_id: ItemId(1), path: path.clone() });
    let epoch = h.m.epoch();
    h.input(Input::Fingerprinted { item_id: ItemId(1), path, result: Ok(fp(1)), epoch });
    h.input(Input::Located {
        item_id: ItemId(1),
        purpose: Purpose::Current,
        found: Located::default(),
        epoch: h.m.epoch(),
    });
    h.event(PlayerEvent::FileLoaded { duration_ms: Some(7_200_000), title: None });
    let cmds = left_for(&mut h, 5);
    assert!(cmds.iter().any(|c| matches!(c, PlayerCmd::Seek(p) if *p > 1_000)), "{cmds:?}");
}

/// Alone in the room it would end the item, although the player is taken back at once.
#[test]
fn an_end_reached_without_a_connection_is_not_told_to_the_room() {
    let mut h = in_step();
    report(&mut h, 1_500, 0);
    connection_lost(&mut h);
    h.later(500).event(PlayerEvent::Seeked { position_ms: 7_199_000 });
    h.event(PlayerEvent::Eof);
    h.later(5_000);
    let playback = playback(Some(1), 0, 1_000, false);
    let welcome = welcome(vec![file_item(1, Some(fp(1)))], playback);
    let effects = h.conn(ConnInput::Connected { welcome, resumed: true });
    let ended = |e: &Effect| matches!(e, Effect::Send(ClientMsg::Report(r)) if r.player == PlayerReport::Ended);
    assert!(!effects.iter().any(ended), "{effects:?}");
}

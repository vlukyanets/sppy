//! The player task: a player that stops answering cannot stop the client.

use std::time::Duration;

use sppy_client_core::player_task::{COMMAND_TIMEOUT, PlayerTaskEvent, spawn_player_task};
use sppy_player::fake::{FakeCmd, FakeConfig, FakePlayer};
use sppy_player::{PlayerCmd, PlayerEvent};
use tokio::sync::mpsc::UnboundedReceiver;

async fn next(rx: &mut UnboundedReceiver<PlayerTaskEvent>) -> PlayerTaskEvent {
    tokio::time::timeout(Duration::from_secs(60), rx.recv())
        .await
        .expect("no event from the player task")
        .expect("the player task ended")
}

/// The next event that is not a position report.
async fn next_but_positions(rx: &mut UnboundedReceiver<PlayerTaskEvent>) -> PlayerTaskEvent {
    loop {
        match next(rx).await {
            PlayerTaskEvent::Event(PlayerEvent::TimePos(_)) => continue,
            other => return other,
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_command_that_never_answers_is_reported_as_timed_out() {
    let (player, remote) = FakePlayer::new(FakeConfig::default());
    let (task, mut rx) = spawn_player_task(player, COMMAND_TIMEOUT);
    remote.hang(true);
    task.send(PlayerCmd::Play);
    match next_but_positions(&mut rx).await {
        PlayerTaskEvent::CommandFailed { cmd: PlayerCmd::Play, timed_out: true, .. } => {}
        other => panic!("{other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn commands_after_a_timeout_still_run() {
    let (player, remote) = FakePlayer::new(FakeConfig::default());
    let (task, mut rx) = spawn_player_task(player, COMMAND_TIMEOUT);
    remote.hang(true);
    task.send(PlayerCmd::Play);
    assert!(matches!(next_but_positions(&mut rx).await, PlayerTaskEvent::CommandFailed { .. }));
    remote.hang(false);
    task.send(PlayerCmd::SetSpeed(1.5));
    assert_eq!(next_but_positions(&mut rx).await, PlayerTaskEvent::Event(PlayerEvent::Speed(1.5)));
    assert_eq!(remote.speed(), 1.5);
}

#[tokio::test(start_paused = true)]
async fn queued_seeks_collapse_to_the_latest() {
    let (player, remote) = FakePlayer::new(FakeConfig::default());
    let (task, mut rx) = spawn_player_task(player, COMMAND_TIMEOUT);
    remote.hang(true);
    task.send(PlayerCmd::Seek(1_000));
    tokio::time::sleep(Duration::from_millis(50)).await;
    task.send(PlayerCmd::Seek(2_000));
    task.send(PlayerCmd::SetSpeed(1.1));
    task.send(PlayerCmd::Seek(3_000));
    task.send(PlayerCmd::SetSpeed(1.2));
    remote.hang(false);
    assert_eq!(next_but_positions(&mut rx).await, PlayerTaskEvent::Event(PlayerEvent::Speed(1.2)));
    let cmds = remote.commands();
    assert!(cmds.contains(&FakeCmd::Seek(3_000)), "{cmds:?}");
    assert!(!cmds.contains(&FakeCmd::Seek(2_000)), "{cmds:?}");
    assert!(!cmds.contains(&FakeCmd::SetSpeed(1.1)), "{cmds:?}");
}

#[tokio::test(start_paused = true)]
async fn events_during_a_slow_command_are_delivered_after_it_in_order() {
    let (player, remote) = FakePlayer::new(FakeConfig::default());
    let (task, mut rx) = spawn_player_task(player, COMMAND_TIMEOUT);
    remote.hang(true);
    task.send(PlayerCmd::Play);
    tokio::time::sleep(Duration::from_millis(50)).await;
    remote.user_pause(false);
    remote.user_pause(true);
    assert!(matches!(next_but_positions(&mut rx).await, PlayerTaskEvent::CommandFailed { .. }));
    assert_eq!(
        next_but_positions(&mut rx).await,
        PlayerTaskEvent::Event(PlayerEvent::Pause(false))
    );
    assert_eq!(next_but_positions(&mut rx).await, PlayerTaskEvent::Event(PlayerEvent::Pause(true)));
}

#[tokio::test(start_paused = true)]
async fn the_end_of_the_player_is_reported_once_with_its_exit_code() {
    let (player, remote) = FakePlayer::new(FakeConfig::default());
    let (_task, mut rx) = spawn_player_task(player, COMMAND_TIMEOUT);
    remote.exit(Some(3));
    assert_eq!(next_but_positions(&mut rx).await, PlayerTaskEvent::Gone { code: Some(3) });
    let rest = tokio::time::timeout(Duration::from_secs(60), rx.recv()).await;
    assert!(matches!(rest, Ok(None)), "the channel closes after Gone: {rest:?}");
}

#[tokio::test(start_paused = true)]
async fn messages_on_screen_wait_for_the_commands_that_keep_it_in_step() {
    let (player, remote) = FakePlayer::new(FakeConfig::default());
    let (task, mut rx) = spawn_player_task(player, COMMAND_TIMEOUT);
    remote.hang(true);
    task.send(PlayerCmd::Pause);
    tokio::time::sleep(Duration::from_millis(50)).await;
    task.send(PlayerCmd::Osd { text: "Everyone is ready".into(), duration_ms: 3_000 });
    task.send(PlayerCmd::Osd { text: "host resumed".into(), duration_ms: 3_000 });
    task.send(PlayerCmd::Play);
    remote.hang(false);
    assert_eq!(
        next_but_positions(&mut rx).await,
        PlayerTaskEvent::Event(PlayerEvent::Pause(false))
    );
    let cmds = remote.commands();
    let play = cmds.iter().position(|c| *c == FakeCmd::Play).expect("played");
    assert!(
        !cmds[..play].iter().any(|c| matches!(c, FakeCmd::Osd(_))),
        "a message was shown before the player was started: {cmds:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn dropping_the_handle_of_a_hung_player_kills_it_at_once() {
    let (player, remote) = FakePlayer::new(FakeConfig::default());
    let (task, rx) = spawn_player_task(player, COMMAND_TIMEOUT);
    remote.hang(true);
    task.send(PlayerCmd::Pause);
    tokio::time::sleep(Duration::from_millis(50)).await;
    task.send(PlayerCmd::Play);
    task.send(PlayerCmd::Osd { text: "x".into(), duration_ms: 3_000 });
    drop(task);
    drop(rx);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!remote.alive(), "the hung player outlived its handle");
}

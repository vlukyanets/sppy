//! What the room is told about my item, fetching the next one ahead, keeping the cache.

mod support;

use std::collections::HashSet;
use std::path::PathBuf;

use sppy_client_machine::api::{DeliveryMode, UiCommand, UiEvent};
use sppy_client_machine::io::{
    ConnInput, DownloadInput, Effect, Input, Located, MachineSettings, PlayerInput, Priority,
    Purpose,
};
use sppy_player_types::{Capabilities, PlayerCmd, PlayerEvent};
use sppy_proto::*;
use support::*;

fn found(h: &mut Harness, id: u64, purpose: Purpose, located: Located) -> Vec<Effect> {
    h.input(Input::Located { item_id: ItemId(id), purpose, found: located, epoch: h.m.epoch() })
}

fn cached() -> Located {
    Located { cached: Some("/cache/x".into()), ..Located::default() }
}

/// Connected with a player and `items`, the first one current; the folders scanned.
fn start(h: &mut Harness, items: Vec<Item>) {
    h.input(Input::LocalScanned { files: 5 });
    let first = items[0].item_id.0;
    h.joined_with_player(welcome(items, playback(Some(first), 0, 0, true)));
}

/// The first item streamed (no copy anywhere), in stream mode.
fn streamed() -> Harness {
    let mut h = Harness::with(MachineSettings { mode: DeliveryMode::Stream, ..settings() });
    start(&mut h, vec![file_item(1, Some(fp(1)))]);
    found(&mut h, 1, Purpose::Current, Located::default());
    h
}

fn loaded() -> PlayerEvent {
    PlayerEvent::FileLoaded { duration_ms: Some(60_000), title: Some("t".into()) }
}

fn ready() -> PlayerReport {
    PlayerReport::Ready
}

#[test]
fn ready_needs_the_reserve_when_streaming() {
    let mut h = streamed();
    assert_eq!(statuses(&h.event(loaded())), []);
    assert_eq!(statuses(&h.event(PlayerEvent::CacheAhead { ms: 9_000, eof: false })), []);
    assert_eq!(statuses(&h.event(PlayerEvent::CacheAhead { ms: 10_000, eof: false })), [ready()]);
    assert_eq!(
        statuses(&h.event(PlayerEvent::CacheAhead { ms: 20_000, eof: false })),
        [],
        "said once"
    );
}

#[test]
fn the_end_of_the_file_in_the_cache_is_ready() {
    let mut h = streamed();
    h.event(loaded());
    assert_eq!(statuses(&h.event(PlayerEvent::CacheAhead { ms: 1_000, eof: true })), [ready()]);
}

#[test]
fn a_local_file_is_ready_at_once() {
    let mut h = Harness::new();
    start(&mut h, vec![file_item(1, Some(fp(1)))]);
    found(&mut h, 1, Purpose::Current, cached());
    assert_eq!(statuses(&h.event(loaded())), [ready()]);
}

#[test]
fn a_player_without_cache_info_is_ready_when_not_buffering() {
    let mut h = Harness::with(MachineSettings { mode: DeliveryMode::Stream, ..settings() });
    h.input(Input::LocalScanned { files: 0 });
    h.connected(welcome(vec![file_item(1, Some(fp(1)))], playback(Some(1), 0, 0, true)));
    let blind = Capabilities { cache_ahead: false, ..caps() };
    h.player(sppy_client_machine::io::PlayerInput::Launched { capabilities: blind });
    found(&mut h, 1, Purpose::Current, Located::default());
    assert_eq!(statuses(&h.event(PlayerEvent::Buffering(true))), []);
    assert_eq!(statuses(&h.event(loaded())), []);
    assert_eq!(statuses(&h.event(PlayerEvent::Buffering(false))), [ready()]);
}

#[test]
fn buffering_after_ready_is_stalled_and_ready_again_with_the_reserve() {
    let mut h = streamed();
    h.event(loaded());
    h.event(PlayerEvent::CacheAhead { ms: 15_000, eof: false });
    assert_eq!(statuses(&h.event(PlayerEvent::Buffering(true))), [PlayerReport::Stalled]);
    h.event(PlayerEvent::CacheAhead { ms: 0, eof: false });
    assert_eq!(statuses(&h.event(PlayerEvent::Buffering(false))), []);
    assert_eq!(statuses(&h.event(PlayerEvent::CacheAhead { ms: 10_000, eof: false })), [ready()]);
}

/// [`streamed`], loaded and ready.
fn watching() -> Harness {
    let mut h = streamed();
    h.event(loaded());
    assert_eq!(statuses(&h.event(PlayerEvent::CacheAhead { ms: 15_000, eof: true })), [ready()]);
    h
}

#[test]
fn the_same_state_is_reported_once() {
    let mut h = watching();
    for _ in 0..100 {
        assert_eq!(reports(&h.later(250).input(Input::Tick)), []);
        assert_eq!(reports(&h.msg(ServerMsg::Room(room()))), []);
    }
}

/// The run's number may be the same by chance: a restarted server counts from the start.
#[test]
fn a_new_connection_gets_a_report_even_with_the_same_run() {
    for resumed in [true, false] {
        let mut h = watching();
        let welcome = welcome(vec![file_item(1, Some(fp(1)))], playback(Some(1), 0, 0, true));
        let effects = h.conn(ConnInput::Connected { welcome, resumed });
        assert_eq!(statuses(&effects), [ready()], "resumed: {resumed}");
    }
}

/// While the connection is down nothing is said: it would be old by the time it is back.
#[test]
fn nothing_is_reported_into_a_lost_connection() {
    let mut h = watching();
    h.conn(ConnInput::Disconnected { reason: "reset".into() });
    assert_eq!(reports(&h.event(PlayerEvent::Buffering(true))), []);
    let welcome = welcome(vec![file_item(1, Some(fp(1)))], playback(Some(1), 0, 0, true));
    let effects = h.conn(ConnInput::Connected { welcome, resumed: true });
    assert_eq!(statuses(&effects), [PlayerReport::Stalled]);
}

fn again(run: u64) -> ServerMsg {
    ServerMsg::Playback(PlaybackState { run: RunId(run), ..playback(Some(1), 0, 0, true) })
}

/// Selected again or repeated, the item is still open in the player: the room hears that,
/// with neither the Ready nor the end of the time before.
#[test]
fn a_restart_of_the_same_item_is_reported_anew() {
    let mut h = watching();
    h.ui(UiCommand::SetReady(true));
    h.event(PlayerEvent::TimePos(60_000));
    h.event(PlayerEvent::Eof);
    let told = reports(&h.msg(again(7)));
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!((told[0].run, &told[0].player, told[0].ready), (RunId(7), &ready(), false));
    assert_eq!(reports(&h.msg(again(7))), []);
}

#[test]
fn ready_is_reported_with_the_player() {
    let mut h = watching();
    let told = reports(&h.ui(UiCommand::SetReady(true)));
    assert!(matches!(&told[..], [r] if r.ready && r.player == ready()), "{told:?}");
    assert_eq!(reports(&h.ui(UiCommand::SetReady(true))), []);
}

/// Only those in control name a link for everyone; the player names a library file after
/// its address, which nobody needs to see.
#[test]
fn given_control_the_title_is_reported() {
    let mut h = Harness::new();
    let mut guest = room();
    guest.control_mode = ControlMode::Selected;
    guest.participants[0].can_control = false;
    let mut w = welcome(vec![url_item(1, "https://x.org/v", ME)], playback(Some(1), 0, 0, true));
    w.room = guest.clone();
    h.joined_with_player(w);
    h.event(loaded());
    let told = reports(&h.event(PlayerEvent::CacheAhead { ms: 15_000, eof: false }));
    assert!(matches!(&told[..], [r] if r.title.is_none() && r.duration_ms.is_none()), "{told:?}");
    guest.participants[0].can_control = true;
    let told = reports(&h.msg(ServerMsg::Room(guest)));
    assert!(
        matches!(&told[..], [r] if r.title.as_deref() == Some("t") && r.duration_ms == Some(60_000)),
        "{told:?}"
    );
    let mut h = streamed();
    h.event(loaded());
    let told = reports(&h.event(PlayerEvent::CacheAhead { ms: 15_000, eof: false }));
    assert!(
        matches!(&told[..], [r] if r.title.is_none() && r.duration_ms == Some(60_000)),
        "a library file: {told:?}"
    );
}

#[test]
fn a_seek_back_takes_the_end_back() {
    let mut h = watching();
    h.event(PlayerEvent::TimePos(60_000));
    assert_eq!(statuses(&h.event(PlayerEvent::Eof)), [PlayerReport::Ended]);
    let at_the_end = h.event(PlayerEvent::Seeked { position_ms: 59_900 });
    assert_eq!(statuses(&at_the_end), [], "still at the end");
    assert_eq!(statuses(&h.event(PlayerEvent::Seeked { position_ms: 10_000 })), [ready()]);
}

#[test]
fn the_end_of_the_file_ends_the_item() {
    let mut h = streamed();
    h.event(loaded());
    assert_eq!(statuses(&h.event(PlayerEvent::Eof)), [PlayerReport::Ended]);
}

#[test]
fn a_late_eof_of_the_previous_file_does_not_end_the_item() {
    let mut h = Harness::new();
    start(&mut h, vec![file_item(1, Some(fp(1))), file_item(2, Some(fp(2)))]);
    found(&mut h, 1, Purpose::Current, cached());
    h.event(loaded());
    h.msg(ServerMsg::Playback(playback(Some(2), 0, 0, true)));
    found(&mut h, 2, Purpose::Current, cached());
    // The first file's end, reported after the second was asked for.
    assert_eq!(statuses(&h.event(PlayerEvent::Eof)), []);
}

#[test]
fn a_load_failure_fails_the_item() {
    let mut h = streamed();
    let effects = h.event(PlayerEvent::LoadFailed { message: "404".into() });
    assert_eq!(
        emitted(&effects),
        [UiEvent::Error("The player could not open the media: 404".into())]
    );
    assert_eq!(statuses(&effects), [PlayerReport::Failed { message: "404".into() }]);
}

#[test]
fn the_next_item_is_prefetched_after_a_local_start() {
    let mut h = Harness::new();
    let next = file_item(2, Some(fp(2)));
    start(&mut h, vec![file_item(1, Some(fp(1))), next.clone()]);
    let effects = found(&mut h, 1, Purpose::Current, cached());
    let asked: Vec<_> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Locate { item_id, purpose: Purpose::Next, .. } => Some(*item_id),
            _ => None,
        })
        .collect();
    assert_eq!(asked, [ItemId(2)]);
    let effects = found(&mut h, 2, Purpose::Next, Located::default());
    assert!(
        matches!(&effects[..], [Effect::EvictCache { .. }, Effect::Download { job, priority: Priority::Prefetch }] if job.file_id == file_id(&next)),
        "{effects:?}"
    );
}

#[test]
fn a_next_item_found_on_this_machine_is_not_prefetched() {
    let mut h = Harness::new();
    start(&mut h, vec![file_item(1, Some(fp(1))), file_item(2, Some(fp(2)))]);
    found(&mut h, 1, Purpose::Current, cached());
    assert_eq!(found(&mut h, 2, Purpose::Next, cached()), []);
    let local = Located { local: Some("/movies/b.mkv".into()), ..Located::default() };
    assert_eq!(found(&mut h, 2, Purpose::Next, local), []);
}

#[test]
fn a_next_item_without_fingerprint_waits_while_my_folders_may_have_it() {
    let mut h = Harness::new();
    start(&mut h, vec![file_item(1, Some(fp(1))), file_item(2, None)]);
    found(&mut h, 1, Purpose::Current, cached());
    assert_eq!(found(&mut h, 2, Purpose::Next, Located::default()), []);
}

#[test]
fn nothing_is_prefetched_when_streaming_or_switched_off() {
    let mut h = Harness::with(MachineSettings { prefetch_next: false, ..settings() });
    start(&mut h, vec![file_item(1, Some(fp(1))), file_item(2, Some(fp(2)))]);
    let effects = found(&mut h, 1, Purpose::Current, cached());
    assert!(!effects.iter().any(|e| matches!(e, Effect::Locate { purpose: Purpose::Next, .. })));
    let mut h = Harness::with(MachineSettings { mode: DeliveryMode::Stream, ..settings() });
    start(&mut h, vec![file_item(1, Some(fp(1))), file_item(2, Some(fp(2)))]);
    let effects = found(&mut h, 1, Purpose::Current, cached());
    assert!(!effects.iter().any(|e| matches!(e, Effect::Locate { purpose: Purpose::Next, .. })));
}

#[test]
fn a_finished_download_trims_the_cache_but_keeps_this_item_and_the_next() {
    let mut h = Harness::new();
    let (a, b) = (file_item(1, Some(fp(1))), file_item(2, Some(fp(2))));
    start(&mut h, vec![a.clone(), b.clone(), file_item(3, Some(fp(3)))]);
    let effects = h.input(Input::Download(DownloadInput::Done { file_id: file_id(&b) }));
    let protected: HashSet<FileId> = [file_id(&a), file_id(&b)].into();
    assert_eq!(effects, [Effect::EvictCache { protected }]);
    h.input(Input::CacheUsed { bytes: 42 });
    assert_eq!(h.snap().local.cache_used_bytes, 42);
}

/// The first one comes after the last one then.
#[test]
fn a_playlist_that_repeats_keeps_its_first_item_during_the_last() {
    for (repeat, first_stays) in [(Repeat::All, true), (Repeat::Off, false), (Repeat::One, false)] {
        let mut h = Harness::new();
        let items = [1, 2, 3].map(|n| file_item(n, Some(fp(n as u8))));
        let [a, _, c] = items.clone();
        h.joined_with_player(welcome(items.to_vec(), playback(Some(3), 0, 0, true)));
        h.msg(ServerMsg::Room(RoomState { repeat, ..room() }));
        let effects = h.input(Input::Download(DownloadInput::Done { file_id: file_id(&c) }));
        let mut protected: HashSet<FileId> = [file_id(&c)].into();
        if first_stays {
            protected.insert(file_id(&a));
        }
        assert_eq!(effects, [Effect::EvictCache { protected }], "{repeat:?}");
    }
}

#[test]
fn clearing_the_cache_keeps_playlist_files() {
    let mut h = Harness::new();
    let a = file_item(1, Some(fp(1)));
    start(&mut h, vec![a.clone()]);
    assert_eq!(
        h.ui(UiCommand::ClearCache),
        [Effect::ClearCache { protected: [file_id(&a)].into() }]
    );
}

#[test]
fn the_delivery_mode_and_media_folders_can_change() {
    let mut h = Harness::new();
    h.ui(UiCommand::SetMode(DeliveryMode::Stream));
    assert_eq!(h.snap().local.mode, DeliveryMode::Stream);
    h.input(Input::LocalScanned { files: 3 });
    let folders = vec![PathBuf::from("/movies")];
    assert_eq!(h.ui(UiCommand::SetMediaFolders(folders.clone())), [Effect::ScanLocal(folders)]);
    assert_eq!(h.snap().local.indexed_files, None, "being scanned");
}

/// A restarted server numbers its runs anew: the same number is another start.
#[test]
fn a_new_join_is_not_ready_even_in_a_run_of_the_same_number() {
    for (resumed, still_ready) in [(true, true), (false, false)] {
        let mut h = Harness::new();
        let item = || vec![file_item(1, None)];
        let mut room_waits = playback(Some(1), 0, 1_000, false);
        room_waits.stage = Stage::Waiting(Wait {
            reason: WaitReason::ItemStart,
            waiting_for: vec![ME],
            then_play: true,
        });
        h.connected(welcome(item(), room_waits.clone()));
        assert!(reports(&h.ui(UiCommand::SetReady(true))).last().unwrap().ready);
        h.conn(ConnInput::Disconnected { reason: "x".into() });
        let effects =
            h.conn(ConnInput::Connected { welcome: welcome(item(), room_waits), resumed });
        assert_eq!(reports(&effects).last().map(|r| r.ready), Some(still_ready));
    }
}

fn asked_next(effects: &[Effect]) -> Vec<ItemId> {
    let next = |e: &Effect| match e {
        Effect::Locate { item_id, purpose: Purpose::Next, .. } => Some(*item_id),
        _ => None,
    };
    effects.iter().filter_map(next).collect()
}

/// The first item played from this machine, with `next` after it.
fn played_locally(next: Vec<Item>) -> Harness {
    let mut h = Harness::new();
    let mut items = vec![file_item(1, Some(fp(1)))];
    items.extend(next);
    start(&mut h, items);
    found(&mut h, 1, Purpose::Current, cached());
    h.event(loaded());
    h
}

#[test]
fn an_item_added_after_the_one_playing_is_prefetched() {
    let mut h = played_locally(vec![]);
    let one = file_item(1, Some(fp(1)));
    let items = vec![one.clone(), file_item(2, Some(fp(2)))];
    assert_eq!(asked_next(&h.msg(ServerMsg::Playlist { items })), [ItemId(2)]);
    // Asked about once, however often the rest of the playlist changes.
    let items = vec![one.clone(), file_item(2, Some(fp(2))), file_item(3, Some(fp(3)))];
    assert_eq!(asked_next(&h.msg(ServerMsg::Playlist { items })), []);
    let items = vec![one, file_item(3, Some(fp(3))), file_item(2, Some(fp(2)))];
    assert_eq!(asked_next(&h.msg(ServerMsg::Playlist { items })), [ItemId(3)]);
}

#[test]
fn a_next_item_is_looked_for_again_once_its_fingerprint_is_known() {
    let mut h = played_locally(vec![file_item(2, None)]);
    let item = file_item(2, Some(fp(2)));
    assert_eq!(asked_next(&h.msg(ServerMsg::ItemChanged { item: item.clone() })), [ItemId(2)]);
    assert_eq!(asked_next(&h.msg(ServerMsg::ItemChanged { item })), []);
}

#[test]
fn a_next_item_is_looked_for_again_once_my_folders_are_scanned() {
    let mut h = played_locally(vec![file_item(2, None)]);
    h.ui(UiCommand::SetMediaFolders(vec![]));
    assert_eq!(asked_next(&h.input(Input::LocalScanned { files: 0 })), [ItemId(2)]);
}

#[test]
fn the_next_item_is_prefetched_when_preload_is_switched_on() {
    let mut h = Harness::with(MachineSettings { mode: DeliveryMode::Stream, ..settings() });
    start(&mut h, vec![file_item(1, Some(fp(1))), file_item(2, Some(fp(2)))]);
    assert_eq!(asked_next(&found(&mut h, 1, Purpose::Current, cached())), []);
    assert_eq!(asked_next(&h.ui(UiCommand::SetMode(DeliveryMode::Preload))), [ItemId(2)]);
}

/// The current item may still need the connection for itself.
#[test]
fn nothing_added_is_prefetched_while_the_current_item_is_not_on_this_machine() {
    let mut h = Harness::new();
    let one = file_item(1, Some(fp(1)));
    start(&mut h, vec![one.clone()]);
    found(&mut h, 1, Purpose::Current, Located::default());
    let items = vec![one, file_item(2, Some(fp(2)))];
    assert_eq!(asked_next(&h.msg(ServerMsg::Playlist { items })), []);
}

/// The first item plays from this machine, the second is being fetched ahead.
fn fetching_ahead() -> Harness {
    let mut h = played_locally(vec![file_item(2, Some(fp(2)))]);
    let effects = found(&mut h, 2, Purpose::Next, Located::default());
    assert!(
        matches!(&effects[..], [Effect::EvictCache { .. }, Effect::Download { .. }]),
        "{effects:?}"
    );
    h
}

fn cancelled(effects: &[Effect]) -> Vec<FileId> {
    let cancel = |e: &Effect| match e {
        Effect::CancelDownload(file_id) => Some(file_id.clone()),
        _ => None,
    };
    effects.iter().filter_map(cancel).collect()
}

#[test]
fn a_prefetch_no_longer_wanted_ends() {
    let (one, two) = (file_item(1, Some(fp(1))), file_item(2, Some(fp(2))));
    let ended = [file_id(&two)];

    let mut h = fetching_ahead();
    let removed = ServerMsg::Playlist { items: vec![one.clone()] };
    assert_eq!(cancelled(&h.msg(removed)), ended, "removed");

    let mut h = fetching_ahead();
    let link = url_item(9, "https://example.invalid/v", ME);
    let items = vec![one.clone(), link, two.clone()];
    assert_eq!(cancelled(&h.msg(ServerMsg::Playlist { items })), ended, "a link is next");
    let back = h.msg(ServerMsg::Playlist { items: vec![one.clone(), two.clone()] });
    assert_eq!(asked_next(&back), [ItemId(2)], "next again");

    let mut h = fetching_ahead();
    // However often the playlist is shuffled, one item is fetched ahead, not all of them.
    let three = file_item(3, Some(fp(3)));
    let items = vec![one, three.clone(), two];
    assert_eq!(cancelled(&h.msg(ServerMsg::Playlist { items })), ended, "another is next");
    let effects = found(&mut h, 3, Purpose::Next, Located::default());
    assert!(
        matches!(&effects[..], [Effect::EvictCache { .. }, Effect::Download { job, priority: Priority::Prefetch }] if job.file_id == file_id(&three)),
        "{effects:?}"
    );

    let mut h = fetching_ahead();
    h.ui(UiCommand::SetMediaFolders(vec![]));
    h.input(Input::LocalScanned { files: 3 });
    let local = Located { local: Some("/movies/b.mkv".into()), ..Located::default() };
    assert_eq!(cancelled(&found(&mut h, 2, Purpose::Next, local)), ended, "in my folders");

    let mut h = fetching_ahead();
    assert_eq!(cancelled(&h.ui(UiCommand::SetMode(DeliveryMode::Stream))), ended, "Stream");

    let mut h = fetching_ahead();
    assert_eq!(cancelled(&h.ui(UiCommand::Disconnect)), ended, "I left");
}

#[test]
fn a_finished_prefetch_is_not_cancelled() {
    let mut h = fetching_ahead();
    let file_id = file_id(&file_item(2, None));
    h.input(Input::Download(DownloadInput::Done { file_id }));
    assert_eq!(cancelled(&h.ui(UiCommand::Disconnect)), []);
}

#[test]
fn an_item_added_while_i_was_away_is_prefetched() {
    let mut h = played_locally(vec![]);
    h.conn(ConnInput::Disconnected { reason: "reset".into() });
    let items = vec![file_item(1, Some(fp(1))), file_item(2, Some(fp(2)))];
    let welcome = welcome(items, playback(Some(1), 0, 0, true));
    let back = h.conn(ConnInput::Connected { welcome, resumed: true });
    assert_eq!(asked_next(&back), [ItemId(2)]);
}

/// The player takes the command but not the file: no event says so, only the command fails.
#[test]
fn a_refused_load_is_told() {
    // Streamed: with a copy on this machine there is another way.
    let mut h = Harness::with(MachineSettings { mode: DeliveryMode::Stream, ..settings() });
    start(&mut h, vec![file_item(1, Some(fp(1))), file_item(2, Some(fp(2)))]);
    let load = |effects: &[Effect]| {
        let mut cmds = player_cmds(effects).into_iter();
        cmds.find(|c| matches!(c, PlayerCmd::Load { .. })).expect("a load")
    };
    let refused = |cmd| {
        Input::Player(PlayerInput::CommandFailed { cmd, timed_out: false, message: "no".into() })
    };
    let first = load(&found(&mut h, 1, Purpose::Current, cached()));
    h.msg(ServerMsg::Playback(playback(Some(2), 0, 0, true)));
    let second = load(&found(&mut h, 2, Purpose::Current, Located::default()));
    h.input(refused(first));
    let effects = h.later(10_000).input(Input::Tick);
    assert_eq!(statuses(&effects), [], "that was the item before");
    // A player that was only slow to answer may still open it.
    let mut effects = h.input(refused(second));
    effects.extend(h.later(4_000).input(Input::Tick));
    assert_eq!(statuses(&effects), []);
    let effects = h.later(2_000).input(Input::Tick);
    assert_eq!(statuses(&effects), [PlayerReport::Failed { message: "no".into() }]);
    assert!(matches!(&emitted(&effects)[..], [UiEvent::Error(e)] if e.contains("no")));
}

#[test]
fn an_item_opened_after_all_did_not_fail() {
    let mut h = Harness::new();
    start(&mut h, vec![file_item(1, Some(fp(1)))]);
    let effects = found(&mut h, 1, Purpose::Current, cached());
    let mut cmds = player_cmds(&effects).into_iter();
    let cmd = cmds.find(|c| matches!(c, PlayerCmd::Load { .. })).expect("a load");
    h.input(Input::Player(PlayerInput::CommandFailed {
        cmd,
        timed_out: false,
        message: "VLC did not answer".into(),
    }));
    let mut effects = h.later(1_000).event(loaded());
    effects.extend(h.later(10_000).input(Input::Tick));
    assert_eq!(statuses(&effects), [ready()]);
}

/// The player still has the item before: it must not play on alone while the room is told
/// that the next one failed.
#[test]
fn a_refused_load_stops_the_item_before() {
    // Streamed: with a copy on this machine there is another way.
    let mut h = Harness::with(MachineSettings { mode: DeliveryMode::Stream, ..settings() });
    start(&mut h, vec![file_item(1, Some(fp(1))), file_item(2, Some(fp(2)))]);
    found(&mut h, 1, Purpose::Current, cached());
    h.event(loaded());
    h.event(PlayerEvent::Pause(false));
    h.msg(ServerMsg::Playback(playback(Some(2), 0, 0, true)));
    let effects = found(&mut h, 2, Purpose::Current, Located::default());
    let mut cmds = player_cmds(&effects).into_iter();
    let cmd = cmds.find(|c| matches!(c, PlayerCmd::Load { .. })).expect("a load");
    h.input(Input::Player(PlayerInput::CommandFailed {
        cmd,
        timed_out: false,
        message: "no".into(),
    }));
    let effects = h.later(6_000).input(Input::Tick);
    assert_eq!(player_cmds(&effects), [PlayerCmd::Pause]);
}

fn position(effects: &[Effect], is: impl Fn(&Effect) -> bool) -> usize {
    effects.iter().position(is).unwrap_or_else(|| panic!("not there: {effects:?}"))
}

/// A server that goes from item to item leaves a part of each behind: only finished
/// downloads would never bring the cache back to its limit.
#[test]
fn the_cache_is_trimmed_before_each_download() {
    let mut h = Harness::new();
    let items = [1, 2, 3].map(|n| file_item(n, Some(fp(n as u8))));
    let [one, two, three] = [0, 1, 2].map(|i| file_id(&items[i]));
    start(&mut h, items.to_vec());
    let trimmed_first = |effects: &[Effect], kept: [&FileId; 2]| {
        let protected: HashSet<FileId> = kept.into_iter().cloned().collect();
        let trim = position(effects, |e| *e == Effect::EvictCache { protected: protected.clone() });
        assert!(trim < position(effects, |e| matches!(e, Effect::Download { .. })), "{effects:?}");
    };
    trimmed_first(&found(&mut h, 1, Purpose::Current, Located::default()), [&one, &two]);
    h.msg(ServerMsg::Playback(playback(Some(2), 0, 0, true)));
    trimmed_first(&found(&mut h, 2, Purpose::Current, Located::default()), [&two, &three]);
    // One fetched ahead.
    let mut h = played_locally(vec![items[1].clone()]);
    trimmed_first(&found(&mut h, 2, Purpose::Next, Located::default()), [&one, &two]);
}

/// VobSub pairs go to the cache as well, also when the item itself is streamed.
#[test]
fn the_cache_is_trimmed_before_subtitles_are_fetched_into_it() {
    let mut h = Harness::with(MachineSettings { mode: DeliveryMode::Stream, ..settings() });
    let item = Item {
        subtitles: vec![Subtitle { index: 0, label: None, ext: "idx".into() }],
        ..file_item(1, Some(fp(1)))
    };
    start(&mut h, vec![item.clone()]);
    let effects = found(&mut h, 1, Purpose::Current, Located::default());
    let protected: HashSet<FileId> = [file_id(&item)].into();
    let trim = position(&effects, |e| *e == Effect::EvictCache { protected: protected.clone() });
    let fetch = position(&effects, |e| matches!(e, Effect::FetchSubtitles { .. }));
    assert!(trim < fetch, "{effects:?}");
}

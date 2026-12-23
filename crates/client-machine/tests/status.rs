//! What the room is told about my item, fetching the next one ahead, keeping the cache.

mod support;

use std::collections::HashSet;
use std::path::PathBuf;

use sppy_client_machine::api::{DeliveryMode, UiCommand, UiEvent};
use sppy_client_machine::io::{
    DownloadInput, Effect, Input, Located, MachineSettings, Priority, Purpose,
};
use sppy_player_types::{Capabilities, PlayerEvent};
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

fn ready() -> MediaStatus {
    MediaStatus::Ready { duration_ms: Some(60_000), title: Some("t".into()) }
}

fn ended(effects: &[Effect]) -> Vec<ItemId> {
    sent(effects)
        .into_iter()
        .filter_map(|m| match m {
            ClientMsg::ItemEnded { item_id } => Some(item_id),
            _ => None,
        })
        .collect()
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
    assert_eq!(statuses(&h.event(PlayerEvent::Buffering(true))), [MediaStatus::Stalled]);
    h.event(PlayerEvent::CacheAhead { ms: 0, eof: false });
    assert_eq!(statuses(&h.event(PlayerEvent::Buffering(false))), []);
    assert_eq!(statuses(&h.event(PlayerEvent::CacheAhead { ms: 10_000, eof: false })), [ready()]);
}

#[test]
fn the_status_is_said_again_when_the_server_forgot_it() {
    let mut h = streamed();
    h.event(loaded());
    h.event(PlayerEvent::CacheAhead { ms: 15_000, eof: true });
    // The server restarted the same item and set everyone to Loading.
    let effects = h.msg(ServerMsg::Room(room()));
    assert_eq!(statuses(&effects), [ready()]);
    let mut r = room();
    r.participants[0].status = ready();
    assert_eq!(statuses(&h.msg(ServerMsg::Room(r))), []);
}

#[test]
fn the_end_of_the_file_ends_the_item() {
    let mut h = streamed();
    h.event(loaded());
    assert_eq!(ended(&h.event(PlayerEvent::Eof)), [ItemId(1)]);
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
    assert_eq!(ended(&h.event(PlayerEvent::Eof)), []);
}

#[test]
fn a_load_failure_fails_the_item() {
    let mut h = streamed();
    let effects = h.event(PlayerEvent::LoadFailed { message: "404".into() });
    assert_eq!(
        emitted(&effects),
        [UiEvent::Error("The player could not open the media: 404".into())]
    );
    assert_eq!(statuses(&effects), [MediaStatus::Failed { message: "404".into() }]);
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
        matches!(&effects[..], [Effect::Download { job, priority: Priority::Prefetch }] if job.file_id == file_id(&next)),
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
fn a_finished_download_trims_the_cache_but_keeps_playlist_files() {
    let mut h = Harness::new();
    let (a, b) = (file_item(1, Some(fp(1))), file_item(2, Some(fp(2))));
    start(&mut h, vec![a.clone(), b.clone(), url_item(3, "https://example.invalid/v", ME)]);
    let effects = h.input(Input::Download(DownloadInput::Done { file_id: file_id(&b) }));
    let protected: HashSet<FileId> = [file_id(&a), file_id(&b)].into();
    assert_eq!(effects, [Effect::EvictCache { protected }]);
    h.input(Input::CacheUsed { bytes: 42 });
    assert_eq!(h.snap().local.cache_used_bytes, 42);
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

/// The server keeps a report in its own words (a library file's title is not the player's
/// to tell): that is no reason to say it again with every message about the room.
#[test]
fn a_status_the_server_has_in_other_words_is_not_said_again() {
    let mut h = streamed();
    h.event(loaded());
    h.event(PlayerEvent::CacheAhead { ms: 10_000, eof: false });
    let mut r = room();
    r.participants[0].status = MediaStatus::Ready { duration_ms: Some(60_000), title: None };
    assert_eq!(statuses(&h.msg(ServerMsg::Room(r.clone()))), []);
    r.participants[0].status = MediaStatus::Loading;
    assert_eq!(statuses(&h.msg(ServerMsg::Room(r))), [ready()], "a status it lost");
}

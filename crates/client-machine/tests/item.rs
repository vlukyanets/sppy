//! The current item's way to the player: local copy, cache, download, stream, links,
//! subtitles, each step an explicit state.

mod support;

use std::path::PathBuf;

use sppy_client_machine::api::{DeliveryMode, LinkQuestion, UiCommand, UiEvent};
use sppy_client_machine::io::{
    ConnInput, DownloadInput, Effect, Input, LocateRequest, Located, PlayerInput, Priority, Purpose,
};
use sppy_client_machine::media::{companion_url, file_url, subtitle_url};
use sppy_common::weblink::WebLink;
use sppy_player_types::{MediaSource, PlayerCmd, PlayerEvent};
use sppy_proto::*;
use support::*;

fn locates(effects: &[Effect]) -> Vec<(ItemId, Purpose, LocateRequest)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Locate { item_id, purpose, request, .. } => {
                Some((*item_id, *purpose, request.clone()))
            }
            _ => None,
        })
        .collect()
}

fn loads(effects: &[Effect]) -> Vec<(MediaSource, Vec<MediaSource>)> {
    player_cmds(effects)
        .into_iter()
        .filter_map(|c| match c {
            PlayerCmd::Load { media, subtitles } => Some((media, subtitles)),
            _ => None,
        })
        .collect()
}

fn downloads(effects: &[Effect]) -> Vec<(FileId, Priority)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Download { job, priority } => Some((job.file_id.clone(), *priority)),
            _ => None,
        })
        .collect()
}

fn cancels(effects: &[Effect]) -> Vec<FileId> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::CancelDownload(id) => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn progress(effects: &[Effect]) -> Vec<Delivery> {
    telemetry(effects).into_iter().flatten().map(|t| t.delivery).collect()
}

fn found(h: &mut Harness, id: u64, located: Located) -> Vec<Effect> {
    h.input(Input::Located {
        item_id: ItemId(id),
        purpose: Purpose::Current,
        found: located,
        epoch: h.m.epoch(),
    })
}

/// Connected with a player, the local folders scanned (with files in them), `items` in the
/// playlist and the first one current.
fn playing(h: &mut Harness, items: Vec<Item>) -> Vec<Effect> {
    h.input(Input::LocalScanned { files: 5 });
    let first = items[0].item_id.0;
    h.joined_with_player(welcome(items, playback(Some(first), 0, 0, true)))
}

fn preload() -> Harness {
    Harness::new()
}

fn streaming() -> Harness {
    Harness::with(sppy_client_machine::io::MachineSettings {
        mode: DeliveryMode::Stream,
        ..settings()
    })
}

#[test]
fn a_library_item_is_looked_for_on_this_machine_first() {
    let mut h = preload();
    let item = file_item(1, Some(fp(1)));
    let effects = playing(&mut h, vec![item.clone()]);
    assert_eq!(
        locates(&effects),
        [(
            ItemId(1),
            Purpose::Current,
            LocateRequest {
                fingerprint: Some(fp(1)),
                file_id: Some(file_id(&item)),
                subtitle_paths: vec![]
            }
        )]
    );
    assert_eq!(loads(&effects), []);
}

/// One of my own files, found by its fingerprint, goes before the cache.
#[test]
fn a_copy_on_this_machine_is_played() {
    for (local, played) in [(None, "/cache/x"), (Some("/movies/a.mkv"), "/movies/a.mkv")] {
        let mut h = preload();
        playing(&mut h, vec![file_item(1, Some(fp(1)))]);
        let local = local.map(PathBuf::from);
        let cached = Some("/cache/x".into());
        let effects = found(&mut h, 1, Located { local, cached, ..Located::default() });
        assert_eq!(loads(&effects), [(MediaSource::Path(played.into()), vec![])]);
        assert_eq!(statuses(&effects), [], "loading, as was said on joining");
        assert_eq!(progress(&effects), [Delivery::Local]);
    }
}

#[test]
fn preload_downloads_then_plays_the_file() {
    let mut h = preload();
    let item = file_item(1, Some(fp(1)));
    playing(&mut h, vec![item.clone()]);
    let effects = found(&mut h, 1, Located::default());
    let job = effects
        .iter()
        .find_map(|e| match e {
            Effect::Download { job, priority: Priority::Current } => Some(job.clone()),
            _ => None,
        })
        .expect("a download");
    assert_eq!(job.url, file_url(RELAY, &file_id(&item).0));
    assert_eq!(job.dest, PathBuf::from("/cache").join(&file_id(&item).0));
    assert_eq!((job.total_hint, job.hash.as_deref()), (Some(1_001), Some("hash1")));
    assert_eq!(progress(&effects), [Delivery::Download { bytes: 0, total: 1_001 }]);
    assert_eq!(
        player_cmds(&effects),
        [PlayerCmd::Osd { text: "Downloading…".into(), duration_ms: 3_000 }]
    );
    assert_eq!(loads(&effects), []);

    let p = h.input(Input::Download(DownloadInput::Progress {
        file_id: file_id(&item),
        bytes: 500,
        total: 1_001,
    }));
    assert_eq!(progress(&p), [Delivery::Download { bytes: 500, total: 1_001 }]);
    let done = h.input(Input::Download(DownloadInput::Done { file_id: file_id(&item) }));
    assert!(
        player_cmds(&done)
            .contains(&PlayerCmd::Osd { text: "Download complete".into(), duration_ms: 3_000 })
    );
    assert_eq!(locates(&done).len(), 1);
    let effects =
        found(&mut h, 1, Located { cached: Some("/cache/x".into()), ..Located::default() });
    assert_eq!(loads(&effects), [(MediaSource::Path("/cache/x".into()), vec![])]);
}

#[test]
fn a_failed_download_falls_back_to_streaming() {
    let mut h = preload();
    let item = file_item(1, Some(fp(1)));
    playing(&mut h, vec![item.clone()]);
    found(&mut h, 1, Located::default());
    let failed =
        h.input(Input::Download(DownloadInput::Failed { file_id: file_id(&item), attempts: 3 }));
    assert_eq!(locates(&failed).len(), 1);
    let effects = found(&mut h, 1, Located::default());
    assert_eq!(downloads(&effects), []);
    assert_eq!(loads(&effects), [(MediaSource::Url(file_url(RELAY, &file_id(&item).0)), vec![])]);
    assert_eq!(progress(&effects), [Delivery::Stream]);
}

/// Preload with a download that failed as the connection was down, now opened as a stream.
fn fallen_back() -> (Harness, Item) {
    let mut h = preload();
    let item = file_item(1, Some(fp(1)));
    playing(&mut h, vec![item.clone()]);
    found(&mut h, 1, Located::default());
    h.conn(ConnInput::Disconnected { reason: "reset".into() });
    h.input(Input::Download(DownloadInput::Failed { file_id: file_id(&item), attempts: 5 }));
    found(&mut h, 1, Located::default());
    (h, item)
}

fn reconnected(h: &mut Harness, item: &Item) -> Vec<Effect> {
    h.conn(ConnInput::Connected {
        welcome: welcome(vec![item.clone()], playback(Some(1), 0, 0, false)),
        resumed: true,
    })
}

#[test]
fn a_download_that_failed_with_the_connection_goes_on_once_it_is_back() {
    let (mut h, item) = fallen_back();
    h.event(failure());
    assert_eq!(locates(&reconnected(&mut h, &item)).len(), 1);
    let effects = found(&mut h, 1, Located::default());
    assert_eq!(downloads(&effects), [(file_id(&item), Priority::Current)]);
}

/// The stream was still opening when the connection came back, and broke only later.
#[test]
fn a_fallback_that_opens_after_the_reconnect_stays_a_stream() {
    let (mut h, item) = fallen_back();
    reconnected(&mut h, &item);
    h.event(PlayerEvent::FileLoaded { duration_ms: Some(600_000), title: None });
    assert_eq!(locates(&h.event(failure())).len(), 1);
    let effects = found(&mut h, 1, Located::default());
    assert_eq!(downloads(&effects), []);
    assert_eq!(loads(&effects).len(), 1);
}

/// The player gave up on the stream only after the connection was back.
#[test]
fn a_fallback_that_never_opened_is_downloaded_after_the_reconnect() {
    let (mut h, item) = fallen_back();
    reconnected(&mut h, &item);
    assert_eq!(locates(&h.event(failure())).len(), 1);
    let effects = found(&mut h, 1, Located::default());
    assert_eq!(downloads(&effects), [(file_id(&item), Priority::Current)]);
}

/// Going back to a download in the middle would take it out of the room's playback.
#[test]
fn a_fallback_that_plays_stays_a_stream() {
    let (mut h, item) = fallen_back();
    h.event(PlayerEvent::FileLoaded { duration_ms: Some(600_000), title: None });
    reconnected(&mut h, &item);
    assert_eq!(locates(&h.event(failure())).len(), 1);
    let effects = found(&mut h, 1, Located::default());
    assert_eq!(downloads(&effects), []);
    assert_eq!(loads(&effects).len(), 1);
}

#[test]
fn an_unknown_fingerprint_waits_then_gives_up() {
    let mut h = preload();
    let effects = playing(&mut h, vec![file_item(1, None)]);
    assert_eq!(locates(&effects), []);
    assert_eq!(statuses(&effects), [PlayerReport::Loading]);
    assert_eq!(locates(&h.later(2_000).input(Input::Tick)), []);
    assert_eq!(locates(&h.later(1_001).input(Input::Tick)).len(), 1);
}

#[test]
fn an_unscanned_folder_is_waited_for() {
    let mut h = preload();
    let effects = h.joined_with_player(welcome(
        vec![file_item(1, Some(fp(1)))],
        playback(Some(1), 0, 0, true),
    ));
    assert_eq!(locates(&effects), []);
    assert_eq!(locates(&h.input(Input::LocalScanned { files: 3 })).len(), 1);
}

#[test]
fn without_local_files_nothing_is_waited_for() {
    let mut h = preload();
    h.input(Input::LocalScanned { files: 0 });
    let effects =
        h.joined_with_player(welcome(vec![file_item(1, None)], playback(Some(1), 0, 0, true)));
    assert_eq!(locates(&effects).len(), 1);
}

#[test]
fn a_fingerprint_arriving_while_identifying_looks_again() {
    let mut h = preload();
    playing(&mut h, vec![file_item(1, None)]);
    let effects = h.msg(ServerMsg::Playlist { items: vec![file_item(1, Some(fp(1)))] });
    assert_eq!(locates(&effects).len(), 1);
}

#[test]
fn a_fingerprint_arriving_while_downloading_switches_to_the_local_copy() {
    let mut h = preload();
    let item = file_item(1, None);
    playing(&mut h, vec![item.clone()]);
    h.later(3_001).input(Input::Tick);
    assert_eq!(downloads(&found(&mut h, 1, Located::default())).len(), 1);
    let effects = h.msg(ServerMsg::Playlist { items: vec![file_item(1, Some(fp(1)))] });
    assert_eq!(locates(&effects).len(), 1);
    let effects =
        found(&mut h, 1, Located { local: Some("/movies/a.mkv".into()), ..Located::default() });
    assert_eq!(cancels(&effects), [file_id(&item)]);
    assert_eq!(loads(&effects), [(MediaSource::Path("/movies/a.mkv".into()), vec![])]);
}

#[test]
fn a_download_goes_on_when_no_local_copy_turns_up() {
    let mut h = preload();
    playing(&mut h, vec![file_item(1, None)]);
    h.later(3_001).input(Input::Tick);
    found(&mut h, 1, Located::default());
    h.msg(ServerMsg::Playlist { items: vec![file_item(1, Some(fp(1)))] });
    let effects = found(&mut h, 1, Located::default());
    assert_eq!((cancels(&effects), loads(&effects), downloads(&effects)), (vec![], vec![], vec![]));
}

fn link(url: &str) -> WebLink {
    WebLink::parse(url).unwrap()
}

#[test]
fn a_link_from_someone_else_asks_first() {
    let mut h = preload();
    let effects = playing(&mut h, vec![url_item(1, "https://video.test/watch?v=1", OTHER)]);
    assert_eq!(locates(&effects), []);
    assert_eq!(loads(&effects), []);
    assert_eq!(statuses(&effects), [PlayerReport::Loading]);
    assert!(player_cmds(&effects).contains(&PlayerCmd::Osd {
        text: "A link to video.test: open it from the sppy window".into(),
        duration_ms: 3_000
    }));
    assert_eq!(
        h.snap().link_question,
        Some(LinkQuestion {
            item_id: ItemId(1),
            link: link("https://video.test/watch?v=1"),
            added_by: "bob".into()
        })
    );
}

/// They send yt-dlp on to the address in the link, here one in my home network: the first by
/// what the page is for, the second as yt-dlp takes it for a link to ign.com.
#[test]
fn a_known_sites_link_that_leads_elsewhere_asks_first() {
    for url in [
        "https://consent.youtube.com/m?continue=http%3A%2F%2F192.168.1.1%2Fadmin",
        "https://www.twitch.tv/a/b/c?a.ign.com/en/videos/1/video/&url=http%3A%2F%2F192.168.1.1%2Fa",
    ] {
        let mut h = preload();
        let effects = playing(&mut h, vec![url_item(1, url, OTHER)]);
        assert_eq!(loads(&effects), []);
        assert_eq!(h.snap().link_question.map(|q| q.link), Some(link(url)));
    }
}

#[test]
fn a_video_of_a_known_site_plays_without_asking() {
    for url in [
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL-x_1&index=2&t=1m30s",
        "https://youtu.be/dQw4w9WgXcQ?si=a-b_c&t=10",
        "https://vimeo.com/123456789/abcdef0123",
        "https://www.twitch.tv/videos/123456?t=0h1m2s",
        "https://www.dailymotion.com/video/x8abcde",
        "https://www.bilibili.com/video/BV1xx411c7mD?p=2",
        "https://soundcloud.com/some-one/a-track_1?utm_source=clipboard&utm_medium=text",
    ] {
        let mut h = preload();
        let effects = playing(&mut h, vec![url_item(1, url, OTHER)]);
        assert_eq!(loads(&effects), [(MediaSource::Link(url.into()), vec![])]);
    }
}

#[test]
fn a_yes_loads_the_asked_link() {
    for yes in [
        UiCommand::AllowLink(link("https://video.test/watch?v=1")),
        UiCommand::SetTrustedSites(vec!["video.test".into()]),
    ] {
        let mut h = preload();
        playing(&mut h, vec![url_item(1, "https://video.test/watch?v=1", OTHER)]);
        let effects = h.ui(yes);
        assert_eq!(
            loads(&effects),
            [(MediaSource::Link("https://video.test/watch?v=1".into()), vec![])]
        );
        assert_eq!(h.snap().link_question, None);
    }
}

/// The server is not to be trusted with the answer: it may put another link in the item's
/// place before the yes comes.
#[test]
fn a_yes_is_about_the_link_that_was_asked_about() {
    let (nice, home) = ("https://video.test/1", "http://192.168.1.1/admin");
    for swapped in [
        ServerMsg::Playlist { items: vec![url_item(1, home, OTHER)] },
        ServerMsg::ItemChanged { item: url_item(1, home, OTHER) },
    ] {
        for yes in [
            UiCommand::AllowLink(link(nice)),
            UiCommand::SetTrustedSites(vec!["video.test".into()]),
        ] {
            let mut h = preload();
            playing(&mut h, vec![url_item(1, nice, OTHER)]);
            let mut effects = h.msg(swapped.clone());
            effects.extend(h.ui(yes));
            assert_eq!(loads(&effects), []);
            assert_eq!(h.snap().link_question.map(|q| q.link), Some(link(home)), "asked anew");
        }
    }
}

#[test]
fn skipping_a_link_fails_it() {
    let mut h = preload();
    playing(&mut h, vec![url_item(1, "https://video.test/watch?v=1", OTHER)]);
    let effects = h.ui(UiCommand::SkipLink(ItemId(1)));
    assert_eq!(
        statuses(&effects),
        [PlayerReport::Failed { message: "Skipped the link to video.test".into() }]
    );
    assert_eq!(h.snap().link_question, None);
}

#[test]
fn a_link_i_added_plays_without_asking() {
    let url = "https://video.test/watch?v=1";
    let mut h = preload();
    h.joined_with_player(empty_welcome());
    h.ui(UiCommand::PlaylistAdd(vec![Source::Url { url: url.into() }]));
    h.msg(ServerMsg::Playlist { items: vec![url_item(1, url, ME)] });
    let effects = h.msg(ServerMsg::Playback(playback(Some(1), 0, 0, false)));
    assert_eq!(loads(&effects), [(MediaSource::Link(url.into()), vec![])]);
    // As a newcomer after the server forgot me: it is still the link I chose.
    h.ui(UiCommand::Disconnect);
    let effects = playing(&mut h, vec![url_item(1, url, OTHER)]);
    assert_eq!(loads(&effects).len(), 1);
}

/// Who added an item is the server's word only.
#[test]
fn a_link_the_server_calls_mine_asks_first() {
    let mut h = preload();
    let effects = playing(&mut h, vec![url_item(1, "http://192.168.1.1/admin", ME)]);
    assert_eq!(loads(&effects), []);
    assert!(h.snap().link_question.is_some());
}

#[test]
fn a_link_that_is_not_plain_http_is_refused() {
    let mut h = preload();
    let effects = playing(&mut h, vec![url_item(1, "file:///etc/passwd", ME)]);
    assert_eq!(loads(&effects), []);
    assert!(matches!(statuses(&effects).last(), Some(PlayerReport::Failed { .. })), "{effects:?}");
}

#[test]
fn vobsub_pairs_are_fetched_before_load_once() {
    let mut h = preload();
    let mut item = file_item(1, Some(fp(1)));
    item.subtitles = vec![Subtitle { index: 0, label: None, ext: "idx".into() }];
    let id = file_id(&item).0;
    let effects = playing(&mut h, vec![item]);
    let idx = PathBuf::from("/cache").join(format!("{id}.sub0.idx"));
    assert_eq!(locates(&effects)[0].2.subtitle_paths, std::slice::from_ref(&idx));
    let effects = found(
        &mut h,
        1,
        Located {
            cached: Some("/cache/x".into()),
            subtitles_present: vec![false],
            ..Located::default()
        },
    );
    assert_eq!(
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::FetchSubtitles { item_id, files, .. } => Some((*item_id, files.clone())),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [(
            ItemId(1),
            vec![
                (subtitle_url(RELAY, &id, 0), idx.clone()),
                (companion_url(RELAY, &id, 0), idx.with_extension("sub")),
            ]
        )]
    );
    assert_eq!(loads(&effects), []);
    let effects = h.input(Input::SubtitlesFetched { item_id: ItemId(1), epoch: h.m.epoch() });
    assert_eq!(locates(&effects).len(), 1);
    // They could not be fetched: the item plays without them, and does not ask again.
    let effects = found(
        &mut h,
        1,
        Located {
            cached: Some("/cache/x".into()),
            subtitles_present: vec![false],
            ..Located::default()
        },
    );
    assert_eq!(loads(&effects), [(MediaSource::Path("/cache/x".into()), vec![])]);
}

#[test]
fn subtitles_go_with_the_media() {
    let mut h = streaming();
    let mut item = file_item(1, Some(fp(1)));
    item.subtitles = vec![
        Subtitle { index: 0, label: None, ext: "srt".into() },
        Subtitle { index: 1, label: None, ext: "idx".into() },
    ];
    let id = file_id(&item).0;
    playing(&mut h, vec![item]);
    let idx = PathBuf::from("/cache").join(format!("{id}.sub1.idx"));
    let effects =
        found(&mut h, 1, Located { subtitles_present: vec![false, true], ..Located::default() });
    assert_eq!(
        loads(&effects),
        [(
            MediaSource::Url(file_url(RELAY, &id)),
            vec![MediaSource::Url(subtitle_url(RELAY, &id, 0)), MediaSource::Path(idx)]
        )]
    );
}

/// One that could not be downloaded, or that the host added since.
#[test]
fn a_cached_item_gets_missing_subtitles_from_the_server() {
    let mut h = preload();
    let mut item = file_item(1, Some(fp(1)));
    item.subtitles =
        (0..2).map(|index| Subtitle { index, label: None, ext: "srt".into() }).collect();
    let id = file_id(&item).0;
    playing(&mut h, vec![item]);
    let effects = found(
        &mut h,
        1,
        Located {
            cached: Some("/cache/x".into()),
            subtitles_present: vec![false, true],
            ..Located::default()
        },
    );
    let on_disk = PathBuf::from("/cache").join(format!("{id}.sub1.srt"));
    assert_eq!(
        loads(&effects),
        [(
            MediaSource::Path("/cache/x".into()),
            vec![MediaSource::Url(subtitle_url(RELAY, &id, 0)), MediaSource::Path(on_disk)]
        )]
    );
}

#[test]
fn a_malformed_file_id_is_refused() {
    let mut h = preload();
    let mut item = file_item(1, Some(fp(1)));
    item.source = Source::File { file_id: FileId("../../etc".into()) };
    let effects = playing(&mut h, vec![item]);
    let text = "The server sent a malformed file id: not playing it".to_owned();
    assert!(emitted(&effects).contains(&UiEvent::Error(text.clone())));
    assert_eq!(statuses(&effects).last(), Some(&PlayerReport::Failed { message: text }));
    assert_eq!(locates(&effects), []);
}

#[test]
fn choose_local_file_fingerprints_then_plays_it() {
    let mut h = preload();
    let item = file_item(1, Some(fp(1)));
    playing(&mut h, vec![item.clone()]);
    found(&mut h, 1, Located::default());
    let path = PathBuf::from("/home/movie.mkv");
    let effects = h.ui(UiCommand::ChooseLocalFile { item_id: ItemId(1), path: path.clone() });
    assert_eq!(
        effects,
        [Effect::Fingerprint { item_id: ItemId(1), path: path.clone(), epoch: h.m.epoch() }]
    );
    let effects = h.input(Input::Fingerprinted {
        item_id: ItemId(1),
        path: path.clone(),
        result: Ok(fp(1)),
        epoch: h.m.epoch(),
    });
    assert_eq!(cancels(&effects), [file_id(&item)]);
    assert_eq!(emitted(&effects), []);
    let effects = found(&mut h, 1, Located::default());
    assert_eq!(loads(&effects), [(MediaSource::Path(path), vec![])]);
}

#[test]
fn a_chosen_file_that_differs_still_plays_with_a_warning() {
    let mut h = preload();
    playing(&mut h, vec![file_item(1, Some(fp(1)))]);
    let path = PathBuf::from("/home/other.mkv");
    h.ui(UiCommand::ChooseLocalFile { item_id: ItemId(1), path: path.clone() });
    let effects = h.input(Input::Fingerprinted {
        item_id: ItemId(1),
        path: path.clone(),
        result: Ok(fp(9)),
        epoch: h.m.epoch(),
    });
    assert_eq!(
        emitted(&effects),
        [UiEvent::Error(
            "The file does not match the server's copy; sync will rely on the position only".into()
        )]
    );
    assert_eq!(loads(&found(&mut h, 1, Located::default())), [(MediaSource::Path(path), vec![])]);
}

#[test]
fn a_chosen_file_that_cannot_be_read_is_not_used() {
    let mut h = preload();
    playing(&mut h, vec![file_item(1, Some(fp(1)))]);
    let path = PathBuf::from("/home/gone.mkv");
    h.ui(UiCommand::ChooseLocalFile { item_id: ItemId(1), path: path.clone() });
    let effects = h.input(Input::Fingerprinted {
        item_id: ItemId(1),
        path,
        result: Err("gone".into()),
        epoch: h.m.epoch(),
    });
    assert_eq!(emitted(&effects), [UiEvent::Error("Cannot read /home/gone.mkv".into())]);
    assert_eq!(locates(&effects), []);
}

#[test]
fn a_new_item_cancels_the_old_download() {
    let mut h = preload();
    let first = file_item(1, Some(fp(1)));
    playing(&mut h, vec![first.clone(), file_item(2, Some(fp(2)))]);
    found(&mut h, 1, Located::default());
    let effects = h.msg(ServerMsg::Playback(playback(Some(2), 0, 0, true)));
    assert_eq!(cancels(&effects), [file_id(&first)]);
    assert_eq!(locates(&effects)[0].0, ItemId(2));
}

/// Left going, it would hold up the download of whatever the room is at by the time the
/// player is opened again: there is one download at a time.
#[test]
fn a_closed_player_cancels_the_download() {
    let mut h = preload();
    let item = file_item(1, Some(fp(1)));
    playing(&mut h, vec![item.clone()]);
    found(&mut h, 1, Located::default());
    assert_eq!(cancels(&h.player(PlayerInput::Gone { code: Some(0) })), [file_id(&item)]);
}

#[test]
fn a_removed_current_item_ignores_its_late_results() {
    let mut h = preload();
    let first = file_item(1, Some(fp(1)));
    playing(&mut h, vec![first.clone(), file_item(2, Some(fp(2)))]);
    h.msg(ServerMsg::Playlist { items: vec![file_item(2, Some(fp(2)))] });
    h.msg(ServerMsg::Playback(playback(Some(2), 0, 0, true)));
    assert_eq!(
        loads(&found(&mut h, 1, Located { cached: Some("/cache/x".into()), ..Located::default() })),
        []
    );
    assert_eq!(
        loads(&h.input(Input::SubtitlesFetched { item_id: ItemId(1), epoch: h.m.epoch() })),
        []
    );
    let done = h.input(Input::Download(DownloadInput::Done { file_id: file_id(&first) }));
    assert_eq!((loads(&done), locates(&done)), (vec![], vec![]));
}

#[test]
fn a_resume_keeps_a_running_download() {
    let mut h = preload();
    let item = file_item(1, Some(fp(1)));
    playing(&mut h, vec![item.clone()]);
    found(&mut h, 1, Located::default());
    h.conn(ConnInput::Disconnected { reason: "reset".into() });
    let effects = h.conn(ConnInput::Connected {
        welcome: welcome(vec![item.clone()], playback(Some(1), 0, 0, true)),
        resumed: true,
    });
    assert_eq!(
        (cancels(&effects), downloads(&effects), locates(&effects)),
        (vec![], vec![], vec![])
    );
    assert_eq!(
        statuses(&effects),
        [PlayerReport::Loading],
        "the new participant learns where I am"
    );
}

const FAILED: &str = "VLC could not open the media";

fn failure() -> PlayerEvent {
    PlayerEvent::LoadFailed { message: FAILED.into() }
}

/// Streams the room's item, already open; then the server goes away.
fn stream_cut_off() -> Harness {
    let mut h = streaming();
    playing(&mut h, vec![file_item(1, Some(fp(1)))]);
    assert_eq!(loads(&found(&mut h, 1, Located::default())).len(), 1);
    h.event(PlayerEvent::FileLoaded { duration_ms: Some(600_000), title: None });
    h.later(5_000).conn(ConnInput::Disconnected { reason: "reset".into() });
    h
}

fn back(h: &mut Harness) -> Vec<Effect> {
    h.later(3_000).conn(ConnInput::Connected {
        welcome: welcome(vec![file_item(1, Some(fp(1)))], playback(Some(1), 0, 0, false)),
        resumed: true,
    })
}

#[test]
fn a_stream_that_broke_with_the_connection_is_opened_again_once_it_is_back() {
    let mut h = stream_cut_off();
    h.later(1_500).event(failure());
    assert_eq!(locates(&back(&mut h)).len(), 1);
    assert_eq!(loads(&found(&mut h, 1, Located::default())).len(), 1);
}

/// The player tries for a while, and may give up only after I am back.
#[test]
fn a_stream_that_breaks_right_after_the_connection_is_back_is_opened_again_once() {
    let mut h = stream_cut_off();
    back(&mut h);
    let effects = h.later(1_000).event(failure());
    assert_eq!((locates(&effects).len(), emitted(&effects).len()), (1, 0), "{effects:?}");
    assert_eq!(loads(&found(&mut h, 1, Located::default())).len(), 1);
    let effects = h.later(1_500).event(failure());
    assert_eq!(locates(&effects), []);
    assert_eq!(statuses(&effects), [could_not_open()]);
}

/// Nothing else would open it again: not the room, nor a click on it in the playlist.
#[test]
fn an_item_that_broke_is_opened_again_when_asked() {
    let mut h = streaming();
    playing(&mut h, vec![file_item(1, Some(fp(1)))]);
    let copy = || Located { local: Some("/films/a.mkv".into()), ..Located::default() };
    assert_eq!(loads(&found(&mut h, 1, copy())).len(), 1);
    assert_eq!(h.ui(UiCommand::RetryItem), [], "nothing is wrong with it");
    // My copy, then the server's file.
    h.event(failure());
    assert_eq!(loads(&found(&mut h, 1, copy())).len(), 1);
    assert_eq!(h.snap().broken, None);
    h.event(failure());
    assert_eq!(h.snap().broken.as_deref(), Some(FAILED));

    let effects = h.ui(UiCommand::RetryItem);
    assert_eq!(locates(&effects).len(), 1);
    assert_eq!(statuses(&effects), [PlayerReport::Loading]);
    assert_eq!(h.snap().broken, None);
    // From the start: my copy may be fine by now, too.
    let opened = loads(&found(&mut h, 1, copy()));
    assert_eq!(opened, [(MediaSource::Path("/films/a.mkv".into()), vec![])]);
}

/// That was my own choice, not something to try again.
#[test]
fn a_skipped_link_is_not_broken() {
    let mut h = preload();
    playing(&mut h, vec![url_item(1, "https://video.test/1", OTHER)]);
    h.ui(UiCommand::SkipLink(ItemId(1)));
    assert_eq!(h.snap().broken, None);
}

#[test]
fn a_link_i_skipped_stays_skipped_when_the_connection_is_back() {
    let mut h = preload();
    let link = url_item(1, "https://video.test/1", OTHER);
    playing(&mut h, vec![link.clone()]);
    h.ui(UiCommand::SkipLink(ItemId(1)));
    h.conn(ConnInput::Disconnected { reason: "reset".into() });
    h.conn(ConnInput::Connected {
        welcome: welcome(vec![link], playback(Some(1), 0, 0, false)),
        resumed: true,
    });
    assert!(h.snap().link_question.is_none());
}

#[test]
fn a_hung_load_relaunches_and_loads_the_item_again() {
    let mut h = preload();
    playing(&mut h, vec![file_item(1, Some(fp(1)))]);
    found(&mut h, 1, Located { cached: Some("/cache/x".into()), ..Located::default() });
    let cmd = PlayerCmd::Load { media: MediaSource::Path("/cache/x".into()), subtitles: vec![] };
    let effects =
        h.player(PlayerInput::CommandFailed { cmd, timed_out: true, message: "no answer".into() });
    assert!(effects.contains(&Effect::KillPlayer) && effects.contains(&Effect::LaunchPlayer));
    let effects = h.player(PlayerInput::Launched { capabilities: caps() });
    assert_eq!(locates(&effects).len(), 1);
    let effects =
        found(&mut h, 1, Located { cached: Some("/cache/x".into()), ..Located::default() });
    assert_eq!(loads(&effects).len(), 1);
    assert_eq!(statuses(&effects), [], "still loading");
}

#[test]
fn nothing_is_resolved_before_the_relay_is_up() {
    let mut h = preload();
    h.input(Input::LocalScanned { files: 0 });
    h.ui(UiCommand::Connect { address: INVITE.into(), nickname: "me".into() });
    h.conn(ConnInput::Connected {
        welcome: welcome(vec![file_item(1, Some(fp(1)))], playback(Some(1), 0, 0, true)),
        resumed: false,
    });
    let effects = h.player(PlayerInput::Launched { capabilities: caps() });
    assert_eq!(locates(&effects), []);
    assert_eq!(locates(&h.input(Input::Relay(Ok(RELAY.into())))).len(), 1);
}

#[test]
fn disconnect_forgets_chosen_files_and_allowed_links() {
    let mut h = preload();
    playing(&mut h, vec![url_item(1, "https://video.test/1", OTHER), file_item(2, Some(fp(2)))]);
    h.ui(UiCommand::AllowLink(link("https://video.test/1")));
    h.ui(UiCommand::ChooseLocalFile { item_id: ItemId(2), path: "/home/a.mkv".into() });
    h.input(Input::Fingerprinted {
        item_id: ItemId(2),
        path: "/home/a.mkv".into(),
        result: Ok(fp(2)),
        epoch: h.m.epoch(),
    });
    h.ui(UiCommand::Disconnect);
    // The same ids on another server are other items.
    let effects = playing(
        &mut h,
        vec![url_item(1, "https://video.test/1", OTHER), file_item(2, Some(fp(2)))],
    );
    assert!(h.snap().link_question.is_some(), "{effects:?}");
    h.msg(ServerMsg::Playback(playback(Some(2), 0, 0, true)));
    assert_eq!(loads(&found(&mut h, 2, Located::default())), [], "downloads, not the chosen file");
}

/// Item ids are numbers each server counts from 1: what a disk task finds for an item of
/// the server I left is not about the new server's item with the same id.
#[test]
fn results_for_the_previous_server_are_not_applied_on_the_next() {
    let mut h = preload();
    playing(&mut h, vec![file_item(1, Some(fp(1)))]);
    let path = PathBuf::from("/home/chosen-on-a.mkv");
    h.ui(UiCommand::ChooseLocalFile { item_id: ItemId(1), path: path.clone() });
    let on_a = h.m.epoch();
    // The fingerprint is still being read when I move to another server.
    h.ui(UiCommand::Disconnect);
    playing(&mut h, vec![file_item(1, Some(fp(7)))]);
    let late = h.input(Input::Fingerprinted {
        item_id: ItemId(1),
        path: path.clone(),
        result: Ok(fp(1)),
        epoch: on_a,
    });
    assert_eq!((emitted(&late), cancels(&late)), (vec![], vec![]));
    let late_lookup = h.input(Input::Located {
        item_id: ItemId(1),
        purpose: Purpose::Current,
        found: Located { local: Some(path.clone()), ..Located::default() },
        epoch: on_a,
    });
    assert_eq!(loads(&late_lookup), []);
    // The new server's own lookup still counts.
    let effects = found(&mut h, 1, Located::default());
    assert!(!loads(&effects).iter().any(|(m, _)| *m == MediaSource::Path(path.clone())));
}

fn copies(local: Option<&str>, cached: Option<&str>) -> Located {
    Located {
        local: local.map(PathBuf::from),
        cached: cached.map(PathBuf::from),
        ..Located::default()
    }
}

/// A damaged copy, or one on a drive pulled out: the server has the item all the same.
#[test]
fn a_copy_that_does_not_open_is_passed_over_for_the_next_way() {
    let mut h = streaming();
    let item = file_item(1, Some(fp(1)));
    playing(&mut h, vec![item.clone()]);
    let all = copies(Some("/movies/a.mkv"), Some("/cache/x"));
    let path = |p: &str| [(MediaSource::Path(p.into()), vec![])];
    assert_eq!(loads(&found(&mut h, 1, all.clone())), path("/movies/a.mkv"));
    let effects = h.event(failure());
    let told = |e: &UiEvent| matches!(e, UiEvent::Error(text) if text.contains("a.mkv"));
    assert!(emitted(&effects).iter().any(told), "{effects:?}");
    assert_eq!(locates(&effects).len(), 1, "{effects:?}");
    assert_eq!(loads(&found(&mut h, 1, all.clone())), path("/cache/x"));
    h.event(failure());
    let stream = MediaSource::Url(file_url(RELAY, &file_id(&item).0));
    assert_eq!(loads(&found(&mut h, 1, all)), [(stream, vec![])]);
    // There is no other way.
    let effects = h.event(failure());
    assert_eq!(locates(&effects), []);
    assert!(matches!(statuses(&effects)[..], [PlayerReport::Failed { .. }]), "{effects:?}");
}

/// Downloaded again it would be the same file.
#[test]
fn a_cached_file_that_does_not_open_is_streamed_also_in_preload() {
    let mut h = preload();
    playing(&mut h, vec![file_item(1, Some(fp(1)))]);
    found(&mut h, 1, copies(None, Some("/cache/x")));
    h.event(failure());
    let effects = found(&mut h, 1, copies(None, Some("/cache/x")));
    assert_eq!(downloads(&effects), []);
    assert!(matches!(loads(&effects)[..], [(MediaSource::Url(_), _)]), "{effects:?}");
}

/// The wrong file picked by hand is not the end of it, and a better one can be picked.
#[test]
fn a_chosen_file_that_does_not_open_gives_way() {
    let mut h = streaming();
    let item = file_item(1, Some(fp(1)));
    playing(&mut h, vec![item.clone()]);
    found(&mut h, 1, Located::default());
    let choose = |h: &mut Harness| {
        h.input(Input::Fingerprinted {
            item_id: ItemId(1),
            path: "/x/wrong.txt".into(),
            result: Ok(fp(2)),
            epoch: h.m.epoch(),
        });
        loads(&found(h, 1, Located::default()))
    };
    let chosen = [(MediaSource::Path("/x/wrong.txt".into()), vec![])];
    assert_eq!(choose(&mut h), chosen);
    h.event(failure());
    let stream = MediaSource::Url(file_url(RELAY, &file_id(&item).0));
    assert_eq!(loads(&found(&mut h, 1, Located::default())), [(stream, vec![])]);
    assert_eq!(choose(&mut h), chosen, "chosen again, it is tried again");
}

/// Whoever switches is tired of waiting for the download.
#[test]
fn switching_to_stream_ends_the_download_of_the_current_item() {
    let mut h = preload();
    let item = file_item(1, Some(fp(1)));
    playing(&mut h, vec![item.clone()]);
    assert_eq!(downloads(&found(&mut h, 1, Located::default())).len(), 1);
    let effects = h.ui(UiCommand::SetMode(DeliveryMode::Stream));
    assert_eq!(cancels(&effects), [file_id(&item)]);
    let stream = MediaSource::Url(file_url(RELAY, &file_id(&item).0));
    assert_eq!(loads(&found(&mut h, 1, Located::default())), [(stream, vec![])]);
}

/// Its fingerprint was waited for before the download already.
#[test]
fn switching_to_stream_does_not_wait_for_the_fingerprint_again() {
    let mut h = preload();
    playing(&mut h, vec![file_item(1, None)]);
    let wait = settings().identify_wait_ms;
    h.later(wait + 100).input(Input::Tick);
    assert_eq!(downloads(&found(&mut h, 1, Located::default())).len(), 1);
    let effects = h.ui(UiCommand::SetMode(DeliveryMode::Stream));
    assert!(effects.iter().any(|e| matches!(e, Effect::Locate { .. })), "{effects:?}");
}

/// Nobody waits for them any more, and they may be endless.
#[test]
fn fetching_subtitles_stops_when_their_item_is_left() {
    let with_vobsub = || Item {
        subtitles: vec![Subtitle { index: 0, label: None, ext: "idx".into() }],
        ..file_item(1, Some(fp(1)))
    };
    let stopped = |effects: &[Effect]| effects.contains(&Effect::CancelSubtitles);
    let mut h = streaming();
    playing(&mut h, vec![with_vobsub(), file_item(2, Some(fp(2)))]);
    assert!(!stopped(&found(&mut h, 1, Located::default())));
    assert!(stopped(&h.msg(ServerMsg::Playback(playback(Some(2), 0, 0, true)))));
    // Those that are there already are not fetched.
    let mut h = streaming();
    playing(&mut h, vec![with_vobsub(), file_item(2, Some(fp(2)))]);
    found(&mut h, 1, Located { subtitles_present: vec![true], ..Located::default() });
    assert!(!stopped(&h.msg(ServerMsg::Playback(playback(Some(2), 0, 0, true)))));
}

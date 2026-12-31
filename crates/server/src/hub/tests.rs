use super::folders::Adding;
use super::slot::tests::{failing_saves, room_config};
use super::work::Settings;
use super::*;
use crate::room::Room;
use crate::scanner::Scanner;
use slot::SharedTokens;
use sppy_common::config::MediaRoot;
use sppy_proto::MediaFolderProblem;
use std::path::Path;
use std::sync::RwLock;

/// The state is lost with the last save: that is told, also when the disk has been full
/// for hours and the log said so back then.
#[tokio::test]
#[expect(clippy::disallowed_methods, reason = "no other test logs that line meanwhile")]
async fn a_failed_last_save_is_told_again() {
    let _alone = failing_saves();
    #[derive(Clone, Default)]
    struct Log(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("state.json/x")).unwrap();
    let (mut hub, _rx) = test_hub(0);
    hub.slots[MAIN].dir = dir.path().to_path_buf();
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::ERROR)
        .with_writer(move || writer.clone())
        .finish();
    let errors = || {
        let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        text.matches("cannot save the room").count()
    };
    tracing::subscriber::with_default(subscriber, || {
        hub.slots[MAIN].save(0, false);
        hub.slots[MAIN].save(1, false);
        assert_eq!(errors(), 1, "said once while it runs");
        hub.shutdown();
    });
    assert_eq!(errors(), 2);
}

/// A hub with an empty main room and no shared folders; scans start `hash_delay_ms`
/// after they are asked for. The receiver gets what the hub sends itself.
fn test_hub(hash_delay_ms: u64) -> (Hub, mpsc::UnboundedReceiver<HubInput>) {
    let config = room_config(rooms::MAIN);
    let tokens = SharedTokens { host: "h".into(), invite: Arc::new(RwLock::new("i".into())) };
    let slot = RoomSlot::new(Room::new(config.clone()), PathBuf::new(), tokens);
    let folders = SharedFolders::new(Vec::new(), false, Adding::NoMediaRoot);
    let (self_tx, self_rx) = mpsc::unbounded_channel();
    let back = self_tx.clone();
    let scanner = Scanner::new(move || {
        let _ = back.send(HubInput::Folders(Event::Back));
    });
    let settings = Settings {
        data_dir: PathBuf::new(),
        links: Default::default(),
        key: crate::library::LibraryKey::fixed(),
        config_file: None,
        hash_delay: Duration::from_millis(hash_delay_ms),
    };
    let work = Work::new(settings, scanner, self_tx);
    let (clock, media) = (ServerClock::new(), Arc::default());
    let hub = Hub::new(vec![slot], clock, PathBuf::new(), config, media, folders, work);
    (hub, self_rx)
}

/// Hand the hub what it sends itself until a scan is among it.
async fn scanned(hub: &mut Hub, rx: &mut mpsc::UnboundedReceiver<HubInput>) {
    loop {
        let next = tokio::time::timeout(Duration::from_secs(10), rx.recv());
        let input = next.await.expect("a scan in time").unwrap();
        let scan = matches!(input, HubInput::LibraryUpdated { .. });
        hub.handle(input);
        if scan {
            return;
        }
    }
}

/// Rescans asked for while one runs wait for it and come as one: scans at once would
/// hash the same files again and write the fingerprint cache through the same
/// temporary file.
#[tokio::test]
async fn rescans_asked_for_during_a_scan_run_after_it_as_one() {
    let (mut hub, mut rx) = test_hub(200);
    for _ in 0..3 {
        hub.on_folders(Event::Rescan);
    }
    let mut scans = 0;
    let quiet = std::time::Duration::from_secs(1);
    while let Ok(Some(input)) = tokio::time::timeout(quiet, rx.recv()).await {
        if matches!(input, HubInput::LibraryUpdated { .. }) {
            scans += 1;
        }
        hub.handle(input);
    }
    assert_eq!(scans, 2, "the first, then one for the two asked for meanwhile");
}

/// A hub whose host may add any folder; no scan starts during the test.
fn hub_sharing(roots: &[(&str, &Path)]) -> (Hub, mpsc::UnboundedReceiver<HubInput>) {
    let (mut hub, rx) = test_hub(600_000);
    let root =
        |(name, path): &(&str, &Path)| MediaRoot { name: (*name).into(), path: path.to_path_buf() };
    let roots = roots.iter().map(root).collect();
    hub.folders = SharedFolders::new(roots, true, Adding::Anywhere);
    (hub, rx)
}

/// Whatever is waiting for a participant now.
async fn waiting(rx: &mut crate::outbound::Inbound) -> Vec<ServerMsg> {
    let mut out = Vec::new();
    let soon = std::time::Duration::from_millis(10);
    while let Ok(Some(sent)) = tokio::time::timeout(soon, rx.recv()).await {
        out.push(sppy_proto::decode_server(sent.text().as_str()).unwrap());
    }
    out
}

async fn seated(hub: &mut Hub, auth: Auth, conn_id: u64) -> (Seat, crate::outbound::Inbound) {
    let (out, sent) = crate::outbound::channel();
    let (reply, seat) = oneshot::channel();
    hub.handle(HubInput::Join { auth, nickname: "a".into(), conn_id, out, reply });
    (seat.await.unwrap().expect("joined"), sent)
}

fn add(hub: &mut Hub, seat: Seat, req_id: u32, path: &Path) {
    let path = path.to_string_lossy().into();
    let action = Action::AddMediaFolder { path, name: None };
    hub.handle(HubInput::Msg { seat, msg: ClientMsg::command(req_id, action) });
}

/// Hand the hub what it sends itself until `done`.
async fn run_until(
    hub: &mut Hub,
    rx: &mut mpsc::UnboundedReceiver<HubInput>,
    done: impl Fn(&Hub) -> bool,
) {
    while !done(hub) {
        let next = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await;
        hub.handle(next.expect("an answer in time").unwrap());
    }
}

fn shown(hub: &Hub) -> Vec<(String, bool)> {
    let ServerMsg::MediaFolders { folders, .. } = hub.folders.message() else { unreachable!() };
    folders.into_iter().map(|f| (f.name, f.available)).collect()
}

async fn denied(sent: &mut crate::outbound::Inbound) -> (u32, ErrorCode) {
    loop {
        let next = tokio::time::timeout(Duration::from_secs(10), sent.recv()).await;
        let msg = next.expect("told").unwrap();
        if let ServerMsg::Denied { req_id, code, .. } =
            sppy_proto::decode_server(msg.text().as_str()).unwrap()
        {
            return (req_id, code);
        }
    }
}

/// A network folder whose server is gone: the rooms go on, the host is told, and other
/// folders can be added. It is there again as soon as it answers.
#[tokio::test]
async fn a_folder_that_does_not_answer_holds_up_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let [gone, good] = ["gone", "good"].map(|name| dir.path().join(name));
    std::fs::create_dir(&gone).unwrap();
    std::fs::create_dir(&good).unwrap();
    let (mut hub, mut rx) = hub_sharing(&[("Films", &gone)]);
    let (answer, answers) = std::sync::mpsc::channel::<()>();
    let answers = std::sync::Mutex::new(answers);
    hub.work.looks.short = Some((gone.clone(), Duration::from_millis(100)));
    let held = gone.clone();
    // Until `answer` is dropped.
    hub.work.looks.before = Some(Arc::new(move |path| {
        if path.starts_with(&held) {
            let _ = answers.lock().unwrap().recv();
        }
    }));
    let (seat, mut sent) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
    let shows = |films| move |hub: &Hub| shown(hub).contains(&("Films".into(), films));
    run_until(&mut hub, &mut rx, shows(false)).await;
    add(&mut hub, seat, 7, &gone.join("more"));
    let run = run_until(&mut hub, &mut rx, |_| false);
    let told = tokio::select! { told = denied(&mut sent) => told, () = run => unreachable!() };
    let problem = MediaFolderProblem::NotFound;
    assert_eq!(told, (7, ErrorCode::MediaFolder { problem }));
    add(&mut hub, seat, 8, &good);
    run_until(&mut hub, &mut rx, |hub| hub.folders.roots().len() == 2).await;
    assert_eq!(shown(&hub), [("Films".into(), false), ("good".into(), true)]);
    drop(answer);
    run_until(&mut hub, &mut rx, shows(true)).await;
}

/// It may only be slow, or back in a moment: what plays from it plays on.
#[tokio::test]
async fn the_files_of_a_folder_that_no_longer_answers_stay() {
    let dir = tempfile::tempdir().unwrap();
    let [gone, good] = ["gone", "good"].map(|name| dir.path().join(name));
    for path in [&gone, &good] {
        std::fs::create_dir(path).unwrap();
        std::fs::write(path.join("film.mkv"), "x").unwrap();
    }
    let (mut hub, mut rx) = hub_sharing(&[("Gone", &gone), ("Good", &good)]);
    hub.work.settings.hash_delay = Duration::ZERO;
    hub.work.settings.data_dir = dir.path().join("data");
    hub.on_folders(Event::Rescan);
    scanned(&mut hub, &mut rx).await;
    std::fs::write(good.join("new.mkv"), "y").unwrap();
    let (answer, answers) = std::sync::mpsc::channel::<()>();
    let answers = std::sync::Mutex::new(answers);
    hub.work.scanner.looks.short = Some((gone.clone(), Duration::from_millis(100)));
    hub.work.scanner.looks.before = Some(Arc::new(move |path| {
        if path == gone {
            let _ = answers.lock().unwrap().recv();
        }
    }));
    hub.on_folders(Event::Rescan);
    scanned(&mut hub, &mut rx).await;
    let titles = |hub: &Hub| {
        let library = hub.media.library.read().unwrap();
        let mut titles: Vec<_> = library.files().map(|f| f.title.clone()).collect();
        titles.sort();
        titles
    };
    assert_eq!(titles(&hub), ["film", "film", "new"]);
    // It answers, and is scanned by itself.
    std::fs::write(dir.path().join("gone/more.mkv"), "z").unwrap();
    drop(answer);
    run_until(&mut hub, &mut rx, |hub| titles(hub).len() == 4).await;
}

/// However it went away, and though nobody saw it come back.
#[tokio::test]
async fn a_scan_that_missed_something_is_made_again() {
    let dir = tempfile::tempdir().unwrap();
    let [films, away] = ["films", "away"].map(|name| dir.path().join(name));
    std::fs::create_dir(&films).unwrap();
    std::fs::write(films.join("film.mkv"), "x").unwrap();
    let (mut hub, mut rx) = hub_sharing(&[("A", &films)]);
    hub.work.settings.hash_delay = Duration::ZERO;
    hub.work.settings.data_dir = dir.path().join("data");
    hub.folders.pause = Duration::from_millis(50);
    let count = |hub: &Hub| hub.media.library.read().unwrap().files().count();
    for more in 1..3 {
        std::fs::rename(&films, &away).unwrap();
        hub.on_folders(Event::Rescan);
        // More than once: it is still away after the first pause.
        for _ in 0..3 {
            scanned(&mut hub, &mut rx).await;
        }
        std::fs::write(away.join(format!("{more}.mkv")), "x").unwrap();
        std::fs::rename(&away, &films).unwrap();
        run_until(&mut hub, &mut rx, |hub| count(hub) == 1 + more).await;
    }
    // Nothing is missed now: no more scans.
    run_until(&mut hub, &mut rx, |hub| !hub.folders.scanning && !hub.folders.rescan_waits).await;
    let quiet = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await;
    assert!(quiet.is_err(), "scanned for no reason");
}

/// The place where a drive is mounted is an empty folder while it is not. It may be
/// mounted after the server has started, or be away for a while.
#[tokio::test]
async fn an_empty_folder_is_scanned_once_something_is_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let films = dir.path().join("films");
    std::fs::create_dir(&films).unwrap();
    let (mut hub, mut rx) = hub_sharing(&[("A", &films)]);
    hub.work.settings.hash_delay = Duration::ZERO;
    hub.work.settings.data_dir = dir.path().join("data");
    hub.folders.pause = Duration::from_millis(50);
    let count = |hub: &Hub| hub.media.library.read().unwrap().files().count();
    hub.on_folders(Event::Rescan);
    for _ in 0..2 {
        scanned(&mut hub, &mut rx).await;
        assert_eq!(count(&hub), 0);
        let quiet = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await;
        assert!(quiet.is_err(), "scanned though it is still empty");
        std::fs::write(films.join("film.mkv"), "x").unwrap();
        run_until(&mut hub, &mut rx, |hub| count(hub) == 1 && !hub.folders.filling).await;
        std::fs::remove_file(films.join("film.mkv")).unwrap();
        hub.on_folders(Event::Rescan);
    }
}

/// The first look may come in the middle of a copy: what is still being written, and
/// what comes after it, is read as well.
#[tokio::test]
async fn a_folder_being_filled_is_scanned_until_it_stays_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let films = dir.path().join("films");
    std::fs::create_dir(&films).unwrap();
    let (mut hub, mut rx) = hub_sharing(&[("A", &films)]);
    hub.work.settings.hash_delay = Duration::ZERO;
    hub.work.settings.data_dir = dir.path().join("data");
    hub.folders.pause = Duration::from_millis(50);
    let sizes = |hub: &Hub| {
        let library = hub.media.library.read().unwrap();
        let mut sizes: Vec<u64> = library.files().map(|f| f.size).collect();
        sizes.sort();
        sizes
    };
    hub.on_folders(Event::Rescan);
    scanned(&mut hub, &mut rx).await;
    std::fs::write(films.join("film.mkv"), "half").unwrap();
    run_until(&mut hub, &mut rx, |hub| sizes(hub) == [4]).await;
    std::fs::write(films.join("film.mkv"), "half and half").unwrap();
    std::fs::write(films.join("second.mkv"), "2").unwrap();
    run_until(&mut hub, &mut rx, |hub| sizes(hub) == [1, 13]).await;
    scanned(&mut hub, &mut rx).await;
    let quiet = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await;
    assert!(quiet.is_err(), "scanned though nothing changes any more");
}

/// It may do so again and again: were the scan running then given up, none would ever
/// bring anything.
#[tokio::test]
async fn a_folder_that_is_back_does_not_spoil_the_scan_running() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("film.mkv"), "x").unwrap();
    let (mut hub, mut rx) = hub_sharing(&[("A", dir.path())]);
    hub.work.settings.hash_delay = Duration::ZERO;
    hub.work.settings.data_dir = dir.path().join("data");
    hub.on_folders(Event::Rescan);
    hub.handle(HubInput::Folders(Event::Back));
    scanned(&mut hub, &mut rx).await;
    assert_eq!(hub.media.library.read().unwrap().files().count(), 1);
    assert!(hub.folders.scanning, "and one more comes");
}

/// A drive that gave errors for a while is seen again when a host joins.
#[tokio::test]
async fn a_folder_that_is_there_again_is_scanned() {
    let dir = tempfile::tempdir().unwrap();
    let films = dir.path().join("films");
    let (mut hub, mut rx) = hub_sharing(&[("A", &films)]);
    hub.work.settings.hash_delay = Duration::ZERO;
    hub.work.settings.data_dir = dir.path().join("data");
    hub.on_folders(Event::Look);
    run_until(&mut hub, &mut rx, |hub| hub.folders.looking.is_empty()).await;
    assert!(!hub.folders.scanning);
    std::fs::create_dir(&films).unwrap();
    std::fs::write(films.join("film.mkv"), "x").unwrap();
    hub.on_folders(Event::Look);
    scanned(&mut hub, &mut rx).await;
    assert_eq!(hub.media.library.read().unwrap().files().count(), 1);
}

/// The host's connection may break while the folder is looked at.
#[tokio::test]
async fn a_folder_is_added_although_its_host_reconnected_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let (mut hub, mut rx) = hub_sharing(&[]);
    let (seat, _sent) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
    add(&mut hub, seat, 7, dir.path());
    let session_token = hub.slots[MAIN].room.session_tokens().next().unwrap().0.to_owned();
    hub.handle(HubInput::Disconnected { seat });
    let (again, _sent) = seated(&mut hub, Auth::Resume { session_token }, 2).await;
    assert_eq!(again.pid, seat.pid);
    run_until(&mut hub, &mut rx, |hub| !hub.folders.roots().is_empty()).await;
}

/// The folder is looked at before it is added: what is asked meanwhile waits for that.
#[tokio::test]
async fn folder_changes_are_made_in_the_order_asked() {
    let dir = tempfile::tempdir().unwrap();
    let [a, b] = ["a", "b"].map(|name| dir.path().join(name));
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let (mut hub, mut rx) = hub_sharing(&[]);
    let (seat, _sent) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
    add(&mut hub, seat, 1, &a);
    let action = Action::RemoveMediaFolder { name: "a".into() };
    hub.handle(HubInput::Msg { seat, msg: ClientMsg::command(2, action) });
    add(&mut hub, seat, 3, &b);
    run_until(&mut hub, &mut rx, |hub| shown(hub).iter().any(|(name, _)| name == "b")).await;
    assert_eq!(shown(&hub), [("b".into(), true)]);
}

/// Nothing forbids it in a config file written by hand.
#[tokio::test]
async fn a_folder_shared_under_two_names_is_there_under_both() {
    let dir = tempfile::tempdir().unwrap();
    let (mut hub, mut rx) = hub_sharing(&[("A", dir.path()), ("B", dir.path())]);
    hub.on_folders(Event::Look);
    run_until(&mut hub, &mut rx, |hub| hub.folders.looking.is_empty()).await;
    assert_eq!(shown(&hub), [("A".into(), true), ("B".into(), true)]);
    assert!(hub.folders.seen.contains_key(dir.path()));
}

/// A folder already shared through a link is known by where the last look found it.
#[cfg(unix)]
#[tokio::test]
async fn a_folder_shared_through_a_link_is_not_added_again() {
    let dir = tempfile::tempdir().unwrap();
    let (films, link) = (dir.path().join("films"), dir.path().join("link"));
    std::fs::create_dir(&films).unwrap();
    std::os::unix::fs::symlink(&films, &link).unwrap();
    let (mut hub, mut rx) = hub_sharing(&[("Link", &link)]);
    let (seat, mut sent) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
    run_until(&mut hub, &mut rx, |hub| hub.folders.looking.is_empty()).await;
    add(&mut hub, seat, 7, &films);
    let run = run_until(&mut hub, &mut rx, |_| false);
    let told = tokio::select! { told = denied(&mut sent) => told, () = run => unreachable!() };
    let problem = MediaFolderProblem::AlreadyShared;
    assert_eq!(told, (7, ErrorCode::MediaFolder { problem }));
}

/// A player may ask for the media the moment its client has the Welcome: the token in it
/// is good by then, not only after the library is on its way too.
#[test]
fn the_token_of_a_join_is_good_before_the_join_is_told() {
    let (mut hub, _rx) = test_hub(0);
    let media = hub.media.clone();
    let (out, mut sent) = crate::outbound::channel();
    let (reply, _seat) = oneshot::channel();
    // Held, it stops the join where the library is read, with the Welcome already sent.
    let library = media.library.write().unwrap();
    let joining = std::thread::spawn(move || {
        let auth = Auth::Invite { token: "i".into() };
        hub.handle(HubInput::Join { auth, nickname: "a".into(), conn_id: 1, out, reply });
    });
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let welcome = runtime.block_on(sent.recv()).unwrap();
    let ServerMsg::Welcome(w) = sppy_proto::decode_server(welcome.text().as_str()).unwrap() else {
        panic!("{}", welcome.text())
    };
    let known = media.sessions.read().unwrap().get(&w.session_token).is_some();
    drop(library);
    joining.join().unwrap();
    assert!(known);
}

/// A folder no longer shared is not served from the moment it goes, not only once the
/// scan of what is left (minutes, with a big library) is done.
#[tokio::test]
async fn the_files_of_a_folder_no_longer_shared_go_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = |name: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join(format!("{name}.mkv")), name).unwrap();
        MediaRoot { name: name.into(), path }
    };
    let (a, b) = (root("a"), root("b"));
    let (mut hub, mut rx) = test_hub(0);
    hub.work.settings.data_dir = dir.path().join("data");
    hub.on_folders(Event::Set(vec![a.clone(), b]));
    scanned(&mut hub, &mut rx).await;
    let key = hub.work.settings.key.clone();
    let id = |name: &str| {
        let (root, rel) = (dir.path().join(name), format!("{name}.mkv"));
        crate::library::file_id(&key, &root, std::path::Path::new(&rel)).0
    };
    assert!(hub.media.resolve(&id("b"), None, false).is_some());

    hub.work.settings.hash_delay = Duration::from_secs(60);
    hub.on_folders(Event::Set(vec![a]));
    assert!(hub.media.resolve(&id("b"), None, false).is_none(), "still served");
    assert!(hub.media.resolve(&id("a"), None, false).is_some());
}

/// A folder renamed (the same path, another name) keeps its files: the playlists and
/// the guests' copies know them by their ids.
#[tokio::test]
async fn the_files_of_a_renamed_folder_keep_their_ids() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("media");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("x.mkv"), "x").unwrap();
    let (mut hub, mut rx) = test_hub(0);
    hub.work.settings.data_dir = dir.path().join("data");
    hub.on_folders(Event::Set(vec![MediaRoot { name: "Old".into(), path: path.clone() }]));
    scanned(&mut hub, &mut rx).await;
    let id = hub.media.library.read().unwrap().files().next().unwrap().file_id.0.clone();

    hub.on_folders(Event::Set(vec![MediaRoot { name: "New".into(), path }]));
    assert!(hub.media.resolve(&id, None, false).is_some(), "gone until the rescan");
    let tree = hub.media.library.read().unwrap().tree();
    assert!(matches!(&tree[..], [LibraryNode::Dir { name, .. }] if name == "New"));
    scanned(&mut hub, &mut rx).await;
    assert!(hub.media.resolve(&id, None, false).is_some(), "another id after the rescan");
}

/// What a connection left behind when its participant came back on another one (its
/// last messages may reach the hub after that) is not taken as theirs.
#[tokio::test]
async fn a_replaced_connection_no_longer_speaks_for_its_participant() {
    let (mut hub, _self_rx) = test_hub(0);
    let mut enter = |auth: Auth, conn_id: u64| {
        let (out, rx) = crate::outbound::channel();
        let (reply, seat) = oneshot::channel();
        let nickname = "a".to_owned();
        hub.handle(HubInput::Join { auth, nickname, conn_id, out, reply });
        (seat, rx)
    };
    let (old, mut old_rx) = enter(Auth::Invite { token: "i".into() }, 1);
    let old = old.await.unwrap().unwrap();
    let session_token = loop {
        let sent = old_rx.recv().await.unwrap();
        if let Ok(ServerMsg::Welcome(w)) = sppy_proto::decode_server(sent.text().as_str()) {
            break w.session_token;
        }
    };
    let (new, mut new_rx) = enter(Auth::Resume { session_token }, 2);
    assert_eq!(new.await.unwrap().unwrap().pid, old.pid);
    waiting(&mut new_rx).await;

    hub.handle(HubInput::Msg { seat: old, msg: ClientMsg::Chat { text: "stale".into() } });
    hub.handle(HubInput::Bye { seat: old });
    hub.handle(HubInput::ProtocolError { seat: old });

    let chat = waiting(&mut new_rx).await;
    assert!(
        !chat.iter().any(|m| matches!(m, ServerMsg::Event(sppy_proto::Event::Chat(_)))),
        "{chat:?}"
    );
    let me = hub.slots[MAIN].room.state().participants.into_iter().find(|p| p.id == old.pid);
    assert!(me.is_some_and(|p| p.connected), "still in, on the new connection");
    assert!(hub.slots[MAIN].conns.contains_key(&old.pid));
}

/// A folder that is not there has the library scanned again and again: with nothing
/// changed nobody has to fetch it anew.
#[tokio::test]
async fn the_library_is_told_on_joining_and_when_it_changes() {
    let (mut hub, _self_rx) = test_hub(0);
    let dir = |name: &str| vec![LibraryNode::Dir { name: name.into(), children: vec![] }];
    let version = |hub: &Hub| hub.media.listing().unwrap().version.clone();
    let told = |hub: &Hub| ServerMsg::Library { version: version(hub) };
    hub.publish_library(0, vec![], dir("Films"));
    let (_, mut rx) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
    assert!(waiting(&mut rx).await.contains(&told(&hub)), "on joining");
    let films = version(&hub);
    hub.publish_library(1, vec![], dir("Films"));
    assert_eq!(waiting(&mut rx).await, [], "nothing new");
    hub.publish_library(2, vec![], dir("Series"));
    assert_ne!(version(&hub), films);
    assert_eq!(waiting(&mut rx).await, [told(&hub)]);
}

/// A file on a disk that takes its time: whoever reads it waits until it is let go.
#[cfg(unix)]
struct Held {
    path: PathBuf,
    pipe: PathBuf,
    text: Vec<u8>,
}

#[cfg(unix)]
impl Held {
    /// Whoever reads a named pipe waits for a writer.
    fn new(path: PathBuf) -> Held {
        let (pipe, text) = (path.with_extension("pipe"), std::fs::read(&path).unwrap());
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        std::fs::remove_file(&path).unwrap();
        std::fs::hard_link(&pipe, &path).unwrap();
        Held { path, pipe, text }
    }

    fn let_go(self) {
        let file = self.path.with_extension("file");
        std::fs::write(&file, &self.text).unwrap();
        // Opens once the reader has it open: before that, the reader would find the file.
        let mut pipe = std::fs::File::options().write(true).open(&self.pipe).unwrap();
        std::fs::rename(&file, &self.path).unwrap();
        std::io::Write::write_all(&mut pipe, &self.text).unwrap();
    }
}

/// `input` handled by the hub, which waits for nothing meanwhile.
#[cfg(unix)]
async fn at_once(mut hub: Hub, input: HubInput) -> Hub {
    let (tx, rx) = oneshot::channel();
    let runtime = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        let _in = runtime.enter();
        hub.handle(input);
        let _ = tx.send(hub);
    });
    let hub = tokio::time::timeout(Duration::from_secs(5), rx).await;
    hub.expect("the disk is waited for").unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn a_config_file_on_a_slow_disk_holds_up_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("server.toml");
    let media = format!("[[media]]\nname = \"A\"\npath = {:?}\n", dir.path());
    std::fs::write(&file, media).unwrap();
    let (mut hub, mut rx) = hub_sharing(&[("A", dir.path())]);
    hub.work.settings.config_file = Some(file.clone());
    let (seat, _sent) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
    let held = Held::new(file.clone());
    let action = Action::RemoveMediaFolder { name: "A".into() };
    let msg = ClientMsg::command(1, action);
    let mut hub = at_once(hub, HubInput::Msg { seat, msg }).await;
    assert_eq!(hub.folders.roots().len(), 1, "not before it is saved");
    held.let_go();
    run_until(&mut hub, &mut rx, |hub| hub.folders.roots().is_empty()).await;
    assert!(!std::fs::read_to_string(&file).unwrap().contains("media"));
}

#[cfg(unix)]
#[tokio::test]
async fn new_links_on_a_slow_disk_hold_up_nobody() {
    let dir = tempfile::tempdir().unwrap();
    tokens::load_or_create(dir.path()).unwrap();
    let (mut hub, mut rx) = test_hub(600_000);
    hub.slots[MAIN] = open_room(dir.path(), room_config(rooms::MAIN)).unwrap();
    let old = hub.slots[MAIN].invite();
    let host = Auth::Host { token: hub.slots[MAIN].tokens.host.clone() };
    let (seat, mut sent) = seated(&mut hub, host, 1).await;
    waiting(&mut sent).await;
    let held = Held::new(dir.path().join(tokens::TOKENS_FILE));
    // Two at once: each gets a new one, the second not from under the first.
    for req_id in 1..=2 {
        let msg = ClientMsg::command(req_id, Action::RotateInvite);
        hub = at_once(hub, HubInput::Msg { seat, msg }).await;
    }
    assert_eq!(hub.slots[MAIN].invite(), old, "not before it is saved");
    held.let_go();
    let mut told = Vec::new();
    while told.len() < 2 {
        let input = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await;
        hub.handle(input.expect("in time").unwrap());
        told.extend(waiting(&mut sent).await.into_iter().filter_map(|m| match m {
            ServerMsg::InviteToken { token } => Some(token),
            _ => None,
        }));
    }
    assert_ne!(told[0], told[1]);
    assert_eq!(hub.slots[MAIN].invite(), told[1]);
    assert_eq!(tokens::load_or_create(dir.path()).unwrap().0.invite, told[1]);
}

/// A hub that shares folders `a` and `b` and keeps them in the file.
fn hub_with_file(dir: &Path) -> (Hub, mpsc::UnboundedReceiver<HubInput>, PathBuf) {
    let file = dir.join("server.toml");
    let media = |name| format!("[[media]]\nname = \"{name}\"\npath = \"/none/{name}\"\n");
    std::fs::write(&file, media("a") + &media("b")).unwrap();
    let (mut hub, rx) = hub_sharing(&[("a", Path::new("/none/a")), ("b", Path::new("/none/b"))]);
    hub.work.settings.config_file = Some(file.clone());
    (hub, rx, file)
}

fn remove(seat: Seat, req_id: u32, name: &str) -> HubInput {
    let action = Action::RemoveMediaFolder { name: name.into() };
    HubInput::Msg { seat, msg: ClientMsg::command(req_id, action) }
}

/// They were asked for while the host was there, however long the saving takes.
#[tokio::test]
async fn folders_removed_right_before_the_host_leaves_are_removed() {
    let dir = tempfile::tempdir().unwrap();
    let (mut hub, mut rx, file) = hub_with_file(dir.path());
    let (seat, _sent) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
    hub.handle(remove(seat, 1, "a"));
    hub.handle(remove(seat, 2, "b"));
    hub.handle(HubInput::Bye { seat });
    run_until(&mut hub, &mut rx, |hub| hub.folders.roots().is_empty()).await;
    assert!(!std::fs::read_to_string(&file).unwrap().contains("media"));
}

#[tokio::test]
async fn folders_removed_right_before_the_server_stops_are_removed() {
    let dir = tempfile::tempdir().unwrap();
    let (mut hub, rx, file) = hub_with_file(dir.path());
    hub.slots[MAIN].dir = dir.path().to_path_buf();
    let (seat, _sent) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
    let tx = hub.self_tx.clone();
    let _ = tx.send(remove(seat, 1, "a"));
    let _ = tx.send(remove(seat, 2, "b"));
    let (done, stopped) = oneshot::channel();
    let _ = tx.send(HubInput::Shutdown { done });
    tokio::spawn(hub.run(rx));
    tokio::time::timeout(Duration::from_secs(10), stopped).await.expect("stops").unwrap();
    assert!(!std::fs::read_to_string(&file).unwrap().contains("media"));
}

/// Someone just removed from the room must not come back with it.
#[cfg(unix)]
#[tokio::test]
async fn the_old_link_is_no_good_while_the_new_one_is_made() {
    let dir = tempfile::tempdir().unwrap();
    tokens::load_or_create(dir.path()).unwrap();
    let (mut hub, mut rx) = test_hub(600_000);
    hub.slots[MAIN] = open_room(dir.path(), room_config(rooms::MAIN)).unwrap();
    let old = hub.slots[MAIN].invite();
    let host = Auth::Host { token: hub.slots[MAIN].tokens.host.clone() };
    let (seat, _sent) = seated(&mut hub, host, 1).await;
    let held = Held::new(dir.path().join(tokens::TOKENS_FILE));
    let msg = ClientMsg::command(1, Action::RotateInvite);
    let mut hub = at_once(hub, HubInput::Msg { seat, msg }).await;
    let join = |hub: &mut Hub, token: &str| {
        let auth = Auth::Invite { token: token.to_owned() };
        hub.join(0, auth, "guest".into()).map(|_| ())
    };
    assert_eq!(join(&mut hub, &old), Err(ErrorCode::BadToken));
    held.let_go();
    run_until(&mut hub, &mut rx, |hub| hub.slots[MAIN].invite() != old).await;
    assert_eq!(join(&mut hub, &old), Err(ErrorCode::BadToken));
    let new = hub.slots[MAIN].invite();
    assert_eq!(join(&mut hub, &new), Ok(()));
}

/// The whole way, as the host sees it.
#[tokio::test]
async fn a_config_file_that_does_not_answer_is_told_and_the_change_made_once_it_does() {
    let dir = tempfile::tempdir().unwrap();
    let (mut hub, mut rx, file) = hub_with_file(dir.path());
    let (seat, mut sent) = seated(&mut hub, Auth::Host { token: "h".into() }, 1).await;
    let (answer, answers) = std::sync::mpsc::channel::<()>();
    let answers = std::sync::Mutex::new(answers);
    hub.work.looks.short = Some((file.clone(), Duration::from_millis(50)));
    hub.work.looks.before = Some(Arc::new(move |path| {
        if path == file {
            let _ = answers.lock().unwrap().recv();
        }
    }));
    hub.handle(remove(seat, 1, "a"));
    let run = run_until(&mut hub, &mut rx, |_| false);
    let told = tokio::select! { told = denied(&mut sent) => told, () = run => unreachable!() };
    let problem = MediaFolderProblem::CannotSave;
    assert_eq!(told, (1, ErrorCode::MediaFolder { problem }));
    assert_eq!(hub.folders.roots().len(), 2);
    // The server can be stopped all the same.
    let stopped = tokio::time::timeout(Duration::from_secs(5), hub.work.finish()).await;
    assert!(stopped.is_ok(), "waits for a disk that does not answer");
    drop(answer);
    run_until(&mut hub, &mut rx, |hub| hub.folders.roots().len() == 1).await;
}

/// Whoever reads a named pipe waits for a writer: a disk that does not answer.
#[cfg(unix)]
fn silent_file(path: &Path) {
    let _ = std::fs::remove_file(path);
    assert!(std::process::Command::new("mkfifo").arg(path).status().unwrap().success());
}

/// Lets go of the thread that waits for `silent_file`, which would outlive the test.
#[cfg(unix)]
fn answer(path: &Path) {
    use std::os::unix::fs::OpenOptionsExt;
    // Fails if nobody waits.
    let _ = std::fs::OpenOptions::new().write(true).custom_flags(0o4000).open(path);
}

/// Run `hub` for a while on a thread of its own; whether it got through all of it.
#[cfg(unix)]
fn in_time(work: impl FnOnce() + Send + 'static) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        work();
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(10)).is_ok()
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_tokens_file_that_does_not_answer_holds_up_no_room() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(tokens::TOKENS_FILE);
    silent_file(&file);
    let (mut hub, _rx) = test_hub(600_000);
    hub.slots[MAIN].dir = dir.path().to_path_buf();
    let looked = in_time(move || {
        for _ in 0..3 {
            hub.slots[MAIN].watch_files(false);
        }
    });
    answer(&file);
    assert!(looked, "the hub waits for the disk");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_new_room_on_a_disk_that_does_not_answer_holds_up_no_room() {
    let data = tempfile::tempdir().unwrap();
    rooms::add(data.path(), "movies").unwrap();
    // `list` only looks whether the tokens file is there, so the state is what hangs.
    let file = rooms::room_dir(data.path(), "movies").join("state.json");
    silent_file(&file);
    let (mut hub, _rx) = test_hub(600_000);
    hub.data_dir = data.path().to_path_buf();
    let (reply, mut refused) = oneshot::channel();
    let (out, _sent) = crate::outbound::channel();
    let auth = Auth::Invite { token: "unknown".into() };
    let join = HubInput::Join { auth, nickname: "a".into(), conn_id: 1, out, reply };
    let (tx, rx) = std::sync::mpsc::channel();
    let handled = in_time(move || {
        hub.handle(join);
        let _ = tx.send(hub);
    });
    let mut hub = if handled {
        rx.recv().unwrap()
    } else {
        answer(&file);
        panic!("the hub waits for the disk");
    };
    assert!(refused.try_recv().is_err(), "answered before the rooms were looked at");
    // Known ones join meanwhile, and nobody waits for ever.
    let _known = seated(&mut hub, Auth::Invite { token: "i".into() }, 2).await;
    hub.refuse_late_joins(hub.clock.now_ms() + ROOMS_LOOKUP_WAIT_MS);
    answer(&file);
    let refused = refused.try_recv();
    assert!(
        matches!(refused, Ok(Err(ServerMsg::Reject { code: ErrorCode::BadToken, .. }))),
        "{refused:?}"
    );
}

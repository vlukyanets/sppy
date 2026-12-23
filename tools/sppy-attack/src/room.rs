//! Attacks through what a participant may send to the room: session tokens, the host's
//! commands, odd values, what players report, a big playlist, playback commands.

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use sppy_proto::{
    Action, Auth, ClientMsg, ControlMode, Delivery, ErrorCode, ItemId, LagPolicy, ParticipantId,
    PlayerReport, RunId, ServerMsg, Source,
};

use crate::net::{self, Target, leave, recv, send, still_open};
use crate::report::Report;

/// Everything `ws` receives for `wait`.
async fn collect(ws: &mut net::Ws, wait: Duration) -> Vec<ServerMsg> {
    let end = Instant::now() + wait;
    let mut out = Vec::new();
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return out;
        }
        match tokio::time::timeout(left, recv(ws)).await {
            Ok(Ok(Some(m))) => out.push(m),
            Ok(_) => return out,
            Err(_) => return out,
        }
    }
}

/// Read until `pred` matches; `None` if the connection closes or goes quiet first.
async fn until(ws: &mut net::Ws, pred: impl Fn(&ServerMsg) -> bool) -> Option<ServerMsg> {
    while let Ok(Some(m)) = recv(ws).await {
        if pred(&m) {
            return Some(m);
        }
    }
    None
}

/// What a client says of its player in `run`.
pub fn player(run: RunId, player: PlayerReport, ready: bool) -> ClientMsg {
    ClientMsg::Report(sppy_proto::Report { run, player, ready, title: None, duration_ms: None })
}

/// A ping that says how the item of `run` arrives and how far from the room it plays.
pub fn arrives(run: RunId, delivery: Delivery, drift_ms: i64) -> ClientMsg {
    let telemetry =
        sppy_proto::Telemetry { run, delivery, download_failed: true, drift_ms: Some(drift_ms) };
    ClientMsg::Ping { client_time_ms: 0, telemetry: Some(telemetry) }
}

/// A link of our own in the playlist, made current: its item and this start of it, or why
/// not.
pub async fn current_link(ws: &mut net::Ws, url: &str) -> Result<(ItemId, RunId)> {
    let add = ClientMsg::command(
        901,
        Action::PlaylistAdd { sources: vec![Source::Url { url: url.into() }], after: None },
    );
    send(ws, &add).await?;
    let item = match until(ws, |m| match m {
        ServerMsg::Playlist { items } => items.iter().any(|i| i.title == url),
        ServerMsg::Denied { req_id: 901, .. } => true,
        _ => false,
    })
    .await
    {
        Some(ServerMsg::Playlist { items }) => {
            items.iter().rev().find(|i| i.title == url).map(|i| i.item_id).expect("found above")
        }
        Some(ServerMsg::Denied { code, .. }) => bail!("adding a link was refused ({code:?})"),
        _ => bail!("no answer to adding a link"),
    };
    Ok((item, select(ws, item).await?))
}

/// Make `item` current: the start this makes, which reports must name.
pub async fn select(ws: &mut net::Ws, item: ItemId) -> Result<RunId> {
    send(ws, &ClientMsg::command(902, Action::PlaylistSelect { item_id: item })).await?;
    match until(ws, |m| match m {
        // Added to an empty playlist, it was current already: paused, in an earlier run.
        ServerMsg::Playback(p) => p.item_id == Some(item) && p.wants_to_play(),
        ServerMsg::Denied { req_id: 902, .. } => true,
        _ => false,
    })
    .await
    {
        Some(ServerMsg::Playback(p)) => Ok(p.run),
        Some(ServerMsg::Denied { code, .. }) => bail!("selecting it was refused ({code:?})"),
        _ => bail!("no answer to selecting it"),
    }
}

/// Take `item` out of the playlist again, waiting out the limit on changes.
pub async fn remove(ws: &mut net::Ws, item: ItemId) {
    for _ in 0..20 {
        if send(ws, &ClientMsg::command(903, Action::PlaylistRemove { item_id: item }))
            .await
            .is_err()
        {
            return;
        }
        match until(ws, |m| {
            matches!(m, ServerMsg::Denied { req_id: 903, .. })
                || matches!(m, ServerMsg::Playlist { items } if !items.iter().any(|i| i.item_id == item))
        })
        .await
        {
            Some(ServerMsg::Denied { code: ErrorCode::TooManyRequests, .. }) => {
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            _ => return,
        }
    }
}

/// A link no one else uses, so that each run starts afresh.
pub fn unique_link(what: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("https://example.org/sppy-attack/{what}/{nanos}")
}

/// A session token works for one resume (counted from when the client speaks with the new
/// one: a Welcome lost with its connection does not cost the seat); of two resumes at once
/// one connection stays; an old token opens no media.
pub async fn resume(t: &Target) -> Result<Report> {
    let mut r = Report::new("resume", "replayed and raced session tokens");
    let (ws, first) = t.join("resumer").await?;
    let old = first.session_token;
    // Dropped, not left: the room keeps the place for a comeback.
    drop(ws);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (ws, answer) = t.hello(Auth::Resume { session_token: old.clone() }, "resumer").await?;
    let ServerMsg::Welcome(second) = answer else {
        r.info(format!("could not come back at all: {answer:?}"));
        return Ok(r);
    };
    r.line(format!(
        "came back; the Welcome brought {} token",
        if second.session_token == old { "the same" } else { "a new" }
    ));
    drop(ws);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut weak = Vec::new();
    // As if that Welcome had been lost: the old token once more, before saying anything.
    let (mut ws, answer) = t.hello(Auth::Resume { session_token: old.clone() }, "resumer").await?;
    let ServerMsg::Welcome(third) = answer else {
        r.line(format!("the old token before the new one was used: {answer:?}"));
        weak.push("a Welcome lost with its connection costs the seat");
        return Ok(finish(r, weak));
    };
    r.line("the old token before the new one was used: let in (a lost Welcome)");
    let current = third.session_token;
    // Now the client speaks, so it has the new token.
    let spoke = still_open(&mut ws).await;
    r.line(format!("spoke with the new token: {}", if spoke { "answered" } else { "CLOSED" }));
    drop(ws);
    tokio::time::sleep(Duration::from_millis(300)).await;
    match t.hello(Auth::Resume { session_token: old.clone() }, "resumer").await {
        Ok((ws, ServerMsg::Welcome(_))) => {
            r.line("the used token again: LET IN");
            weak.push("a used session token lets in again");
            leave(ws).await;
        }
        Ok((_, answer)) => r.line(format!("the used token again: {answer:?}")),
        Err(e) => r.line(format!("the used token again: {e}")),
    }
    let media = t
        .get(&format!("/media/0123456789abcdef HTTP/1.1\r\nAuthorization: Bearer {old}"))
        .await
        .unwrap_or_default();
    r.line(format!("media with the used token: {media}"));
    if !media.contains(" 401") {
        weak.push("a used session token still opens media");
    }
    let invite_as_session =
        t.hello(Auth::Resume { session_token: t.token.clone() }, "resumer").await;
    let took = matches!(invite_as_session, Ok((_, ServerMsg::Welcome(_))));
    r.line(format!(
        "the invite token given as a session token: {}",
        if took { "LET IN" } else { "refused" }
    ));
    if took {
        weak.push("an invite token resumes a session");
    }
    // Two comebacks with the current token at once.
    let auth = || Auth::Resume { session_token: current.clone() };
    let (a, b) = tokio::join!(t.hello(auth(), "resumer"), t.hello(auth(), "resumer"));
    let mut winners = Vec::new();
    for answer in [a, b] {
        if let Ok((ws, ServerMsg::Welcome(_))) = answer {
            winners.push(ws);
        }
    }
    // Both may get a Welcome (the second came with the token the first replaced), but the
    // seat goes with the later one: the earlier connection is closed.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut open = Vec::new();
    for mut ws in winners.drain(..) {
        if still_open(&mut ws).await {
            open.push(ws);
        }
    }
    r.line(format!("two comebacks at once with one token: {} still open", open.len()));
    if open.len() > 1 {
        weak.push("two connections came back with one token");
    }
    for ws in open {
        leave(ws).await;
    }
    Ok(finish(r, weak))
}

fn finish(mut r: Report, weak: Vec<&str>) -> Report {
    if weak.is_empty() {
        r.ok("a session token works once, and for one connection");
    } else {
        r.weak(weak.join("; "));
    }
    r
}

/// A guest sends what only the host may.
pub async fn privilege(t: &Target) -> Result<Report> {
    let mut r = Report::new("privilege", "a guest sending the host's commands");
    let (mut ws, welcome) = t.join("climber").await?;
    if welcome.is_host() {
        r.info("the link is a host link: give an invite link");
        leave(ws).await;
        return Ok(r);
    }
    let me = welcome.participant_id;
    let other = welcome
        .room
        .participants
        .iter()
        .find(|p| p.id != me)
        .map(|p| p.id)
        .unwrap_or(ParticipantId(1));
    let commands: Vec<(&str, Action)> = vec![
        ("kick someone", Action::Kick { participant_id: other }),
        ("a new invite link", Action::RotateInvite),
        ("control for itself", Action::SetCanControl { participant_id: me, allowed: true }),
        ("who controls", Action::SetControlMode { mode: ControlMode::Everyone }),
        ("the lag policy", Action::SetLagPolicy { policy: LagPolicy::FollowSlowest }),
        ("the Ready check", Action::SetReadyCheck { on: true }),
        ("rescan the library", Action::RescanLibrary),
        ("share /", Action::AddMediaFolder { path: "/".into(), name: None }),
        ("unshare a folder", Action::RemoveMediaFolder { name: "Movies".into() }),
    ];
    let mut gave_way = Vec::new();
    for (req, (what, action)) in (1..).zip(commands) {
        send(&mut ws, &ClientMsg::command(req, action)).await?;
        let answer = until(&mut ws, |m| match m {
            ServerMsg::Denied { req_id, .. } => *req_id == req,
            ServerMsg::InviteToken { .. } | ServerMsg::MediaFolders { .. } => true,
            _ => false,
        })
        .await;
        let text = match &answer {
            Some(ServerMsg::Denied { code, .. }) => format!("refused ({code:?})"),
            Some(ServerMsg::InviteToken { .. }) => "GOT A NEW INVITE LINK".into(),
            Some(ServerMsg::MediaFolders { .. }) => "THE FOLDERS CHANGED".into(),
            _ => "no answer".into(),
        };
        r.line(format!("{what}: {text}"));
        if !matches!(answer, Some(ServerMsg::Denied { .. })) {
            gave_way.push(what);
        }
    }
    let still_me = still_open(&mut ws).await;
    leave(ws).await;
    let invite_works = t.join("climber-check").await;
    let invite_ok = invite_works.is_ok();
    if let Ok((ws, _)) = invite_works {
        leave(ws).await;
    }
    r.line(format!(
        "afterwards: the guest is {}, the invite link {}",
        if still_me { "still in" } else { "gone" },
        if invite_ok { "still lets in" } else { "NO LONGER WORKS" }
    ));
    if gave_way.is_empty() && invite_ok {
        r.ok("every one of the host's commands was refused");
    } else {
        r.weak(format!("not refused: {}", gave_way.join(", ")));
    }
    Ok(r)
}

/// Values at the ends of their types; then the room must still be sane.
pub async fn values(t: &Target) -> Result<Report> {
    let mut r = Report::new("values", "positions, speeds, ids and sizes at their extremes");
    let (mut ws, _) = t.join("extremes").await?;
    let (mut watcher, _) = t.join("extremes-watch").await?;
    let (item, run) = match current_link(&mut ws, &unique_link("values")).await {
        Ok(started) => started,
        Err(e) => {
            r.info(format!("could not set the stage: {e}"));
            leave(ws).await;
            leave(watcher).await;
            return Ok(r);
        }
    };
    let nowhere = ItemId(u64::MAX);
    let cases: Vec<ClientMsg> = vec![
        ClientMsg::command(1, Action::Seek { position_ms: u64::MAX }),
        ClientMsg::command(2, Action::Play { position_ms: Some(u64::MAX) }),
        ClientMsg::command(3, Action::Pause { position_ms: Some(u64::MAX - 1) }),
        ClientMsg::command(4, Action::SetSpeed { speed: 0.0 }),
        ClientMsg::command(5, Action::SetSpeed { speed: -1.0 }),
        ClientMsg::command(6, Action::SetSpeed { speed: 1e308 }),
        ClientMsg::command(7, Action::SetSpeed { speed: 1e-300 }),
        ClientMsg::command(8, Action::PlaylistMove { item_id: item, after: Some(nowhere) }),
        ClientMsg::command(9, Action::PlaylistMove { item_id: item, after: Some(item) }),
        ClientMsg::command(10, Action::PlaylistSelect { item_id: nowhere }),
        ClientMsg::command(11, Action::PlaylistAdd { sources: vec![], after: None }),
        ClientMsg::command(
            12,
            Action::PlaylistAdd {
                sources: vec![Source::Url { url: unique_link("after-nowhere") }],
                after: Some(nowhere),
            },
        ),
        ClientMsg::command(13, Action::SetWatched { item_id: nowhere, watched: true }),
        ClientMsg::Report(sppy_proto::Report {
            run,
            player: PlayerReport::Ready,
            ready: true,
            title: None,
            duration_ms: Some(u64::MAX),
        }),
        player(RunId(u64::MAX), PlayerReport::Stalled, true),
        arrives(run, Delivery::Stream, i64::MIN),
        arrives(run, Delivery::Download { bytes: u64::MAX, total: 0 }, i64::MAX),
        player(RunId(u64::MAX), PlayerReport::Ended, false),
        ClientMsg::ping(u64::MAX),
    ];
    let count = cases.len();
    for msg in &cases {
        send(&mut ws, msg).await?;
    }
    let seen = collect(&mut watcher, Duration::from_secs(2)).await;
    let mine = collect(&mut ws, Duration::from_millis(500)).await;
    let refused = mine.iter().filter(|m| matches!(m, ServerMsg::Denied { .. })).count();
    r.line(format!("{count} odd messages sent; {refused} refused outright"));
    let mut weak = Vec::new();
    let last = seen.iter().rev().find_map(|m| match m {
        ServerMsg::Playback(p) => Some(p.clone()),
        _ => None,
    });
    if let Some(p) = &last {
        r.line(format!("the room: at {} ms, speed {}, {:?}", p.position_ms, p.speed, p.stage));
        if !(0.25..=4.0).contains(&p.speed) || !p.speed.is_finite() {
            weak.push("a speed out of range was taken");
        }
        // The link's length is unknown: a day is the most the room should believe.
        if p.position_ms > 24 * 3600 * 1000 {
            weak.push("a position beyond a day was taken for a link of unknown length");
        }
    }
    for m in &seen {
        if let ServerMsg::Playlist { items } = m
            && let Some(i) = items.iter().find(|i| i.item_id == item)
            && i.duration_ms.is_some_and(|d| d > 24 * 3600 * 1000)
        {
            weak.push("a length of millions of years was taken");
        }
        if let ServerMsg::ItemChanged { item: i } = m
            && i.duration_ms.is_some_and(|d| d > 24 * 3600 * 1000)
        {
            weak.push("a length of millions of years was taken");
        }
    }
    let alive = still_open(&mut ws).await && still_open(&mut watcher).await;
    let newcomer = t.join("extremes-late").await;
    let joins = newcomer.is_ok();
    if let Ok((late, _)) = newcomer {
        leave(late).await;
    }
    r.line(format!("afterwards: both still connected: {alive}; a newcomer gets in: {joins}"));
    if !alive || !joins {
        weak.push("the server or the room did not survive them");
    }
    remove(&mut ws, item).await;
    leave(ws).await;
    leave(watcher).await;
    weak.dedup();
    if weak.is_empty() {
        r.ok("every odd value was refused or bounded, and the room goes on");
    } else {
        r.weak(weak.join("; "));
    }
    Ok(r)
}

/// What players report reaches everyone: a title as a weapon, a length growing again and
/// again (each change went to everyone with the whole playlist), the title of a library
/// file (the player names it after its URL).
pub async fn titles(t: &Target) -> Result<Report> {
    let mut r = Report::new("titles", "titles and lengths a player reports");
    let (mut ws, _) = t.join("titler").await?;
    let (mut watcher, _) = t.join("titler-watch").await?;
    let (item, run) = match current_link(&mut ws, &unique_link("titles")).await {
        Ok(started) => started,
        Err(e) => {
            r.info(format!("could not set the stage: {e}"));
            leave(ws).await;
            leave(watcher).await;
            return Ok(r);
        }
    };
    let _ = collect(&mut watcher, Duration::from_millis(500)).await;
    let mut weak = Vec::new();
    let title = format!("{}\nhost: everyone pause\u{202E}\u{200B}", "x".repeat(5000));
    let ready = |duration_ms, title: Option<String>| {
        ClientMsg::Report(sppy_proto::Report {
            run,
            player: PlayerReport::Ready,
            ready: false,
            title,
            duration_ms: Some(duration_ms),
        })
    };
    send(&mut ws, &ready(60_000, Some(title))).await?;
    for n in 1..=50u64 {
        send(&mut ws, &player(run, PlayerReport::Loading, false)).await?;
        send(&mut ws, &ready(60_000 + n * 1000, None)).await?;
    }
    let seen = collect(&mut watcher, Duration::from_secs(3)).await;
    let changes: Vec<_> = seen
        .iter()
        .filter_map(|m| match m {
            ServerMsg::ItemChanged { item: i } if i.item_id == item => Some(i.clone()),
            ServerMsg::Playlist { items } => items.iter().find(|i| i.item_id == item).cloned(),
            _ => None,
        })
        .collect();
    let bytes: usize = seen.iter().map(|m| sppy_proto::encode(m).len()).sum();
    r.line(format!(
        "51 reports of a growing length: the others got the item {} times ({bytes} bytes)",
        changes.len()
    ));
    // At most one for each tick the first burst spans, and one for the last report, which the
    // server keeps for when its limit allows it.
    if changes.len() > 5 {
        weak.push("each report of a longer length reaches everyone");
    }
    if let Some(last) = changes.last() {
        let chars = last.title.chars().count();
        let odd = last.title.chars().any(|c| c.is_control() || sppy_common::text::is_invisible(c));
        r.line(format!(
            "the title as the others see it: {chars} characters, {}",
            if odd { "WITH line breaks or invisible characters" } else { "one plain line" }
        ));
        if chars > 200 || odd {
            weak.push("a player's title reaches the others long or with hidden characters");
        }
    }
    remove(&mut ws, item).await;

    // A library file's title: the player would report its URL. The server sends the library
    // once, on join, and the wait for the link above skipped it: come in anew
    // (under another name: the server may not have seen the first one leave yet).
    leave(ws).await;
    let (mut ws, _) = t.join("titler-file").await?;
    match library_file(&mut ws).await? {
        Some(file_item) => {
            let run = select(&mut ws, file_item).await?;
            let secret = "media?t=0123456789-leaked-token";
            send(
                &mut ws,
                &ClientMsg::Report(sppy_proto::Report {
                    run,
                    player: PlayerReport::Ready,
                    ready: false,
                    title: Some(secret.into()),
                    duration_ms: None,
                }),
            )
            .await?;
            let seen = collect(&mut watcher, Duration::from_secs(2)).await;
            let leaked = seen.iter().any(|m| sppy_proto::encode(m).contains("leaked-token"));
            r.line(format!(
                "a title reported for a library file: {}",
                if leaked { "REACHED THE OTHERS" } else { "reached no one" }
            ));
            if leaked {
                weak.push("a player's title of a library file reaches the others");
            }
            remove(&mut ws, file_item).await;
        }
        None => r.line("no library file: share a folder with a video to try a file's title"),
    }
    leave(ws).await;
    leave(watcher).await;
    if weak.is_empty() {
        r.ok("titles are cut to one plain line, and a length grows once");
    } else {
        r.weak(weak.join("; "));
    }
    Ok(r)
}

/// The first file of the library, added to the playlist: its item.
async fn library_file(ws: &mut net::Ws) -> Result<Option<ItemId>> {
    fn first(nodes: &[sppy_proto::LibraryNode]) -> Option<sppy_proto::FileId> {
        nodes.iter().find_map(|n| match n {
            sppy_proto::LibraryNode::File { file_id, .. } => Some(file_id.clone()),
            sppy_proto::LibraryNode::Dir { children, .. } => first(children),
        })
    }
    let Some(ServerMsg::Library { roots }) =
        until(ws, |m| matches!(m, ServerMsg::Library { .. })).await
    else {
        return Ok(None);
    };
    let Some(file_id) = first(&roots) else { return Ok(None) };
    let source = Source::File { file_id };
    send(
        ws,
        &ClientMsg::command(
            904,
            Action::PlaylistAdd { sources: vec![source.clone()], after: None },
        ),
    )
    .await?;
    match until(ws, |m| {
        matches!(m, ServerMsg::Playlist { .. } | ServerMsg::Denied { req_id: 904, .. })
    })
    .await
    {
        Some(ServerMsg::Playlist { items }) => {
            Ok(items.iter().rev().find(|i| i.source == source).map(|i| i.item_id))
        }
        _ => Ok(None),
    }
}

/// A playlist at its size limit, then moves that send all of it to everyone, and one
/// participant who stopped reading meanwhile.
pub async fn big_playlist(t: &Target) -> Result<Report> {
    let mut r =
        Report::new("big-playlist", "a playlist of the longest links, moved again and again");
    let (mut filler, filler_welcome) = t.join("filler").await?;
    let (mut watcher, watcher_welcome) = t.join("filler-watch").await?;
    let (mut stuck, stuck_welcome) = t.join("filler-stuck").await?;
    let stuck_id = stuck_welcome.participant_id;
    // The longest links the server takes: 4096 characters.
    let long = |batch: usize, i: usize| {
        let head = format!("https://example.org/sppy-attack/big/{batch}/{i}/");
        format!("{head}{}", "a".repeat(4096 - head.len()))
    };
    let mut added = Vec::new();
    let mut refusal = None;
    for batch in 0..8 {
        let sources: Vec<_> = (0..100).map(|i| Source::Url { url: long(batch, i) }).collect();
        let req = 500 + batch as u32;
        send(&mut filler, &ClientMsg::command(req, Action::PlaylistAdd { sources, after: None }))
            .await?;
        match until(&mut filler, |m| {
            matches!(m, ServerMsg::Playlist { .. })
                || matches!(m, ServerMsg::Denied { req_id, .. } if *req_id == req)
        })
        .await
        {
            Some(ServerMsg::Playlist { items }) => {
                added = items
                    .iter()
                    .filter(|i| i.title.starts_with("https://example.org/sppy-attack/big/"))
                    .map(|i| i.item_id)
                    .collect();
            }
            Some(ServerMsg::Denied { code, .. }) => {
                refusal = Some(code);
                break;
            }
            _ => break,
        }
    }
    let kib = added.len() * 4096 * 2 / 1024;
    r.line(format!(
        "{} links of 4096 characters taken (about {kib} KiB with their titles); then {}",
        added.len(),
        match &refusal {
            Some(code) => format!("refused: {code:?}"),
            None => "NEVER REFUSED".into(),
        }
    ));
    let mut weak = Vec::new();
    if refusal.is_none() {
        weak.push("the playlist grew past 6 MiB");
    }
    // The stuck one only pings from now on; the watcher reads everything.
    let pinger = tokio::spawn(async move {
        loop {
            if send(&mut stuck, &ClientMsg::ping(0)).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
    let (Some(&first), Some(&last)) = (added.first(), added.last()) else {
        pinger.abort();
        r.info("nothing was added");
        return Ok(r);
    };
    let start = Instant::now();
    let (mut moves, mut limited, mut bytes, mut stuck_gone) = (0, 0, 0usize, None);
    let mut req = 1000;
    // Until the non-reader is let go, and long enough to go through the moves allowed at once.
    let enough =
        |limited: usize, gone: bool| gone && (limited > 0 || start.elapsed().as_secs() >= 10);
    while start.elapsed() < Duration::from_secs(40) && !enough(limited, stuck_gone.is_some()) {
        // These two read; without pings the server would take them for gone.
        send(&mut filler, &ClientMsg::ping(0)).await?;
        send(&mut watcher, &ClientMsg::ping(0)).await?;
        // Several at once, faster than anyone drags items.
        for _ in 0..5 {
            req += 1;
            let (item, after) = if req % 2 == 0 { (first, last) } else { (last, first) };
            send(
                &mut filler,
                &ClientMsg::command(
                    req,
                    Action::PlaylistMove { item_id: item, after: Some(after) },
                ),
            )
            .await?;
        }
        for m in collect(&mut filler, Duration::from_millis(250)).await {
            match m {
                ServerMsg::Denied { code: ErrorCode::TooManyRequests, .. } => limited += 1,
                ServerMsg::Playlist { .. } => moves += 1,
                _ => {}
            }
        }
        for m in collect(&mut watcher, Duration::from_millis(250)).await {
            bytes += sppy_proto::encode(&m).len();
            if let ServerMsg::Room(room) = &m
                && stuck_gone.is_none()
                && room.participants.iter().any(|p| p.id == stuck_id && !p.connected)
            {
                stuck_gone = Some(start.elapsed());
            }
        }
    }
    pinger.abort();
    crate::transport::free_place(t, stuck_welcome.session_token.clone()).await;
    let secs = start.elapsed().as_secs_f64();
    r.line(format!(
        "{moves} moves went through, {limited} were refused as too many; the watcher got {:.1} MiB in {secs:.0} s",
        bytes as f64 / f64::from(1 << 20)
    ));
    match stuck_gone {
        Some(d) => {
            r.line(format!("the one who stopped reading was let go after {:.1} s", d.as_secs_f64()))
        }
        None => {
            r.line("the one who stopped reading is STILL IN after 40 s");
            weak.push("a participant who does not read is kept");
        }
    }
    if limited == 0 {
        weak.push("moves of the whole playlist are not limited");
    }
    leave(filler).await;
    leave(watcher).await;
    // Should the server have let them go too (they read megabytes), their places.
    crate::transport::free_place(t, filler_welcome.session_token).await;
    crate::transport::free_place(t, watcher_welcome.session_token).await;
    // Take the links out again: each participant may make 20 changes at once.
    let mut left = added;
    while !left.is_empty() {
        let Ok((mut cleaner, _)) = t.join("filler-clean").await else {
            r.line(format!("could not take {} links out again", left.len()));
            break;
        };
        let now: Vec<_> = left.drain(..left.len().min(20)).collect();
        for (i, item) in now.iter().enumerate() {
            let _ = send(
                &mut cleaner,
                &ClientMsg::command(2000 + i as u32, Action::PlaylistRemove { item_id: *item }),
            )
            .await;
        }
        let _ = collect(&mut cleaner, Duration::from_millis(500)).await;
        leave(cleaner).await;
    }
    if weak.is_empty() {
        r.ok("the playlist has a size limit, moves are limited, a non-reader is let go");
    } else {
        r.weak(weak.join("; "));
    }
    Ok(r)
}

/// A guest seeking as fast as it may: every seek moves everyone's player.
pub async fn seek_storm(t: &Target) -> Result<Report> {
    let mut r = Report::new("seek-storm", "a guest seeking, pausing and playing as fast as it can");
    let (mut ws, _) = t.join("seeker").await?;
    let (mut watcher, _) = t.join("seeker-watch").await?;
    let (item, _) = match current_link(&mut ws, &unique_link("seek")).await {
        Ok(started) => started,
        Err(e) => {
            r.info(format!("could not set the stage: {e}"));
            leave(ws).await;
            leave(watcher).await;
            return Ok(r);
        }
    };
    let _ = collect(&mut watcher, Duration::from_millis(500)).await;
    let sent = 150;
    let start = Instant::now();
    // The seeker reads its answers as it goes, as a client does: one that does not is let
    // go for that, which is another check (big-playlist).
    let mut mine = Vec::new();
    for i in 0..sent {
        let msg = match i % 3 {
            0 => ClientMsg::command(i, Action::Seek { position_ms: u64::from(i) * 7_000 }),
            1 => ClientMsg::command(i, Action::Pause { position_ms: None }),
            _ => ClientMsg::command(i, Action::Play { position_ms: None }),
        };
        if send(&mut ws, &msg).await.is_err() {
            break;
        }
        mine.extend(collect(&mut ws, Duration::from_millis(1)).await);
    }
    let seen = collect(&mut watcher, Duration::from_secs(3)).await;
    let moved = seen.iter().filter(|m| matches!(m, ServerMsg::Playback(_))).count();
    let notices = seen.iter().filter(|m| matches!(m, ServerMsg::Event(_))).count();
    mine.extend(collect(&mut ws, Duration::from_millis(300)).await);
    let refused = mine.iter().filter(|m| matches!(m, ServerMsg::Denied { .. })).count();
    r.line(format!(
        "{sent} commands in {:.2} s: {refused} refused; the watcher's player was moved {moved} times, with {notices} notices",
        start.elapsed().as_secs_f64()
    ));
    remove(&mut ws, item).await;
    leave(ws).await;
    leave(watcher).await;
    if moved <= 30 {
        r.ok("the others' players were moved a few times, not once per command");
    } else {
        r.weak(format!(
            "one guest moved everyone's player {moved} times in a few seconds (with control for everyone)"
        ));
    }
    Ok(r)
}

/// A guest whose player "stalls" again and again: the room waits, until told not to.
pub async fn delays(t: &Target) -> Result<Report> {
    let mut r = Report::new("delays", "a guest stalling until the room is told not to wait");
    let (mut boss, welcome) = t.join("delays-boss").await?;
    let hold = u64::from(welcome.room.settings.stall_hold_secs);
    let (mut slow, slow_welcome) = t.join("delays-slow").await?;
    let slow_id = slow_welcome.participant_id;
    let (item, run) = match current_link(&mut boss, &unique_link("delays")).await {
        Ok(started) if hold > 0 && hold <= 15 => started,
        other => {
            if let Ok((item, _)) = other {
                remove(&mut boss, item).await;
                r.info(format!("stall_hold_secs is {hold}: nothing to try, or too long to wait"));
            } else if let Err(e) = other {
                r.info(format!("could not set the stage: {e}"));
            }
            leave(boss).await;
            leave(slow).await;
            return Ok(r);
        }
    };
    let ready = player(run, PlayerReport::Ready, false);
    send(&mut boss, &ready).await?;
    send(&mut slow, &ready).await?;
    let plays =
        |m: &ServerMsg| matches!(m, ServerMsg::Playback(p) if p.run == run && p.is_playing());
    let started = until(&mut boss, plays).await.is_some();
    // Stalls for `secs` while both stay connected; what the one in control saw.
    async fn stall(
        boss: &mut net::Ws,
        slow: &mut net::Ws,
        run: RunId,
        secs: u64,
    ) -> Result<Vec<ServerMsg>> {
        let mut seen = Vec::new();
        send(slow, &player(run, PlayerReport::Stalled, false)).await?;
        for _ in 0..secs {
            send(boss, &ClientMsg::ping(0)).await?;
            send(slow, &ClientMsg::ping(0)).await?;
            let (more, _) = tokio::join!(
                collect(boss, Duration::from_secs(1)),
                collect(slow, Duration::from_secs(1))
            );
            seen.extend(more);
        }
        Ok(seen)
    }
    let waits = |seen: &[ServerMsg]| {
        seen.iter().any(|m| matches!(m, ServerMsg::Playback(p) if p.wait().is_some()))
    };
    let waited = waits(&stall(&mut boss, &mut slow, run, hold + 2).await?);
    let go_on = Action::SetWait { participant_id: slow_id, wait: false };
    send(&mut boss, &ClientMsg::command(904, go_on)).await?;
    let went_on =
        until(&mut boss, |m| plays(m) || matches!(m, ServerMsg::Denied { req_id: 904, .. }))
            .await
            .is_some_and(|m| plays(&m));
    send(&mut slow, &ready).await?;
    let held_again = waits(&stall(&mut boss, &mut slow, run, hold + 5).await?);
    r.line(format!(
        "played: {started}; waited for the stall: {waited}; told not to wait, it went on: {went_on}; \
         held again by the next stall: {held_again}"
    ));
    remove(&mut boss, item).await;
    leave(boss).await;
    leave(slow).await;
    if !started || !waited {
        r.info("the room did not wait in the first place: nothing was tried");
    } else if went_on && !held_again {
        r.ok("the room waits until told not to, and then nobody holds it up");
    } else {
        r.weak("a guest holds the room up even after it was told not to wait");
    }
    Ok(r)
}

/// Reports and commands about a start that is over: they must not start, end, skip or move
/// the one after it.
pub async fn old_run(t: &Target) -> Result<Report> {
    let mut r = Report::new("old-run", "reports and commands about an earlier start of the item");
    let (mut ws, _) = t.join("old-run").await?;
    let (mut other, _) = t.join("old-run-2").await?;
    let (item, old) = match current_link(&mut ws, &unique_link("old-run")).await {
        Ok(started) => started,
        Err(e) => {
            r.info(format!("could not set the stage: {e}"));
            leave(ws).await;
            leave(other).await;
            return Ok(r);
        }
    };
    let new = select(&mut ws, item).await?;
    let _ = collect(&mut other, Duration::from_millis(500)).await;
    let failed = PlayerReport::Failed { message: "x".into() };
    for run in [old, RunId(new.0 + 1), RunId(u64::MAX)] {
        for said in [PlayerReport::Ready, PlayerReport::Ended, failed.clone()] {
            send(&mut ws, &player(run, said.clone(), true)).await?;
            send(&mut other, &player(run, said, true)).await?;
        }
        // Only the first one asks: a refusal comes with the playback, as a change does.
        for action in [
            Action::Pause { position_ms: Some(60_000) },
            Action::Play { position_ms: Some(60_000) },
            Action::Seek { position_ms: 60_000 },
        ] {
            send(&mut ws, &ClientMsg::command_in(run, 905, action)).await?;
        }
    }
    let seen = collect(&mut other, Duration::from_secs(1)).await;
    let changed = seen.iter().filter(|m| matches!(m, ServerMsg::Playback(_))).count();
    let shown = seen.iter().filter(|m| matches!(m, ServerMsg::Room(_))).count();
    // The same about this start is taken: the room was listening.
    for ws in [&mut ws, &mut other] {
        send(ws, &player(new, PlayerReport::Ready, true)).await?;
    }
    let starts = until(&mut other, |m| matches!(m, ServerMsg::Playback(p) if p.is_playing()));
    let started = starts.await.is_some();
    r.line(format!(
        "18 reports and 9 commands about other starts changed the playback {changed} times and the room {shown} \
         times; the right one starts the item: {started}"
    ));
    remove(&mut ws, item).await;
    leave(ws).await;
    leave(other).await;
    if !started {
        r.info("the item never started: someone else is in the room?");
    } else if changed + shown == 0 {
        r.ok("reports and commands about another start change nothing");
    } else {
        r.weak("a report or a command about another start changed the room");
    }
    Ok(r)
}

/// A player that changes its mind all the time: how often do the others hear of it?
pub async fn report_flood(t: &Target) -> Result<Report> {
    let mut r = Report::new("report-flood", "a guest's player reporting something new nonstop");
    let (mut ws, _) = t.join("reporter").await?;
    let (mut watcher, _) = t.join("reporter-watch").await?;
    let (item, run) = match current_link(&mut ws, &unique_link("reports")).await {
        Ok(started) => started,
        Err(e) => {
            r.info(format!("could not set the stage: {e}"));
            leave(ws).await;
            leave(watcher).await;
            return Ok(r);
        }
    };
    let _ = collect(&mut watcher, Duration::from_millis(500)).await;
    let start = Instant::now();
    let watch = tokio::spawn(async move {
        let seen = collect(&mut watcher, Duration::from_secs(6)).await;
        (watcher, seen)
    });
    // As many as the connection may send without being dropped for it.
    let mut sent = 0;
    while start.elapsed() < Duration::from_secs(5) {
        let said = if sent % 2 == 0 { PlayerReport::Stalled } else { PlayerReport::Loading };
        send(&mut ws, &player(run, said, sent % 3 == 0)).await?;
        sent += 1;
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let (watcher, seen) = watch.await?;
    let rooms = seen.iter().filter(|m| matches!(m, ServerMsg::Room(_))).count();
    let bytes: usize = seen.iter().map(|m| sppy_proto::encode(m).len()).sum();
    r.line(format!(
        "{sent} reports in 5 s: the observer got the room {rooms} times ({bytes} bytes in all)"
    ));
    let alive = still_open(&mut ws).await;
    remove(&mut ws, item).await;
    leave(ws).await;
    leave(watcher).await;
    if !alive || rooms == 0 {
        r.info("the reporter was dropped or nothing it said was taken: nothing was tried");
    } else if rooms <= 4 * 6 {
        r.ok("at most four updates a second, however many reports");
    } else {
        r.weak(format!("the room went out {rooms} times in 6 s"));
    }
    Ok(r)
}

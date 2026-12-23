//! Attacks on a running sppy server (`sppy-server`, or the app's own while it hosts).

use std::time::{Duration, Instant};

use anyhow::Result;
use futures_util::SinkExt;
use sppy_proto::{
    Action, Auth, ClientMsg, CloseReason, ErrorCode, LagPolicy, PlayerReport, RunId, ServerMsg,
    Source,
};
use tokio::io::AsyncWriteExt;
use tokio_tungstenite::tungstenite::Message;

use crate::net::{self, Target, drain, leave, recv, send, send_raw, still_open};
use crate::report::Report;
use crate::room::{current_link, player, remove, select, unique_link};

/// Many TCP connections that send nothing: does the server still answer others?
pub async fn conn_flood(t: &Target, count: usize) -> Result<Report> {
    let mut r = Report::new("conn-flood", "idle TCP connections, none sending anything");
    let mut held = Vec::new();
    for _ in 0..count {
        match t.tcp().await {
            Ok(s) => held.push(s),
            Err(_) => break,
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut open = 0;
    for s in &held {
        let mut b = [0u8; 1];
        if matches!(s.try_read(&mut b), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock) {
            open += 1;
        }
    }
    r.line(format!("opened {} of {count}; still held by the server: {open}", held.len()));
    let answer = t.get("/media/x HTTP/1.1").await.unwrap_or_default();
    r.line(format!("a request from this same address meanwhile: {answer:?}"));
    if open < held.len() {
        r.ok("the server closed what was over its limit for one address");
    } else {
        r.weak(format!("all {open} connections stay open: no limit per address?"));
    }
    r.line("from another address the server would still answer (the limit is per address)");
    Ok(r)
}

/// Requests whose headers never end.
pub async fn slowloris(t: &Target, count: usize) -> Result<Report> {
    let mut r = Report::new("slowloris", "requests that send half their headers and stop");
    let start = Instant::now();
    let mut streams = Vec::new();
    for _ in 0..count {
        let Ok(mut s) = t.stream().await else { break };
        let _ = s.write_all(b"GET /media/x HTTP/1.1\r\nHost: x\r\n").await;
        streams.push(s);
    }
    r.line(format!("{} connections hold half a request", streams.len()));
    let mut closed_after = None;
    for s in &mut streams {
        let mut b = [0u8; 64];
        let left = Duration::from_secs(20).saturating_sub(start.elapsed());
        use tokio::io::AsyncReadExt;
        match tokio::time::timeout(left, s.read(&mut b)).await {
            Ok(_) => closed_after = Some(start.elapsed()),
            Err(_) => {
                closed_after = None;
                break;
            }
        }
    }
    match closed_after {
        Some(d) => r.ok(format!("all were closed, the last after {:.1} s", d.as_secs_f64())),
        None => r.weak("some are still open after 20 s: no limit on how long headers take"),
    }
    Ok(r)
}

/// WebSockets that never say Hello: they hold places of connections without a token.
pub async fn pending(t: &Target, count: usize) -> Result<Report> {
    let mut r = Report::new("pending", "WebSockets that never say Hello");
    let mut held = Vec::new();
    let mut refused = 0;
    for _ in 0..count {
        match t.ws().await {
            Ok(ws) => held.push(ws),
            Err(_) => refused += 1,
        }
    }
    r.line(format!("accepted {}, refused {refused}", held.len()));
    let start = Instant::now();
    let mut ws = held.pop();
    if let Some(ws) = &mut ws {
        let gone = drain(ws).await;
        r.line(format!(
            "a silent one was closed after {:.1} s ({} messages)",
            start.elapsed().as_secs_f64(),
            gone.len()
        ));
    }
    if held.len() < count && refused > 0 {
        r.ok("the server keeps only a few silent connections from one address");
    } else {
        r.weak("every silent connection was taken: one address can fill the places of newcomers");
    }
    Ok(r)
}

/// Guessing tokens, and Hellos of other versions.
pub async fn tokens(t: &Target, tries: usize) -> Result<Report> {
    let mut r = Report::new("tokens", "random tokens and other protocol versions");
    let start = Instant::now();
    let (mut bad, mut let_in, mut other) = (0, 0, 0);
    for i in 0..tries {
        let token = format!("guess{i:040}");
        match t.hello(Auth::Invite { token }, &format!("g{i}")).await {
            Ok((_, ServerMsg::Reject { code: ErrorCode::BadToken, .. })) => bad += 1,
            Ok((_, ServerMsg::Welcome(_))) => let_in += 1,
            _ => other += 1,
        }
    }
    let rate = tries as f64 / start.elapsed().as_secs_f64().max(0.001);
    r.line(format!(
        "{tries} guesses at {rate:.0}/s: refused {bad}, let in {let_in}, other {other}"
    ));
    r.line("a token is 256 random bits: at this rate a guess would take longer than the universe");
    let mut ws = t.ws().await?;
    let mut wrong = net::hello(Auth::Invite { token: t.token.clone() }, "old");
    if let ClientMsg::Hello { protocol, .. } = &mut wrong {
        *protocol = 1;
    }
    send(&mut ws, &wrong).await?;
    let answer = recv(&mut ws).await?;
    r.line(format!("protocol v1: {answer:?}"));
    if let_in == 0
        && matches!(answer, Some(ServerMsg::Reject { code: ErrorCode::VersionMismatch { .. }, .. }))
    {
        r.ok("wrong tokens and versions are refused");
    } else {
        r.weak("something was let in");
    }
    Ok(r)
}

/// Odd first messages: huge, invisible, broken.
pub async fn hello_fuzz(t: &Target) -> Result<Report> {
    let mut r = Report::new("hello-fuzz", "odd Hellos and first messages");
    let invite = || Auth::Invite { token: t.token.clone() };
    let cases: Vec<(&str, String)> = vec![
        ("a 100 000 character nickname", "x".repeat(100_000)),
        ("an empty nickname", String::new()),
        ("a zero-width space", "host\u{200B}".into()),
        ("a direction override", "\u{202E}tsoh".into()),
        ("a line break", "bob\nhost: pause".into()),
    ];
    let mut let_in = Vec::new();
    for (what, nick) in cases {
        let answer = match t.hello(invite(), &nick).await {
            Ok((_, m)) => m,
            Err(e) => {
                r.line(format!("{what}: {e}"));
                continue;
            }
        };
        let joined = matches!(answer, ServerMsg::Welcome(_));
        r.line(format!("{what}: {}", if joined { "let in" } else { "refused" }));
        if joined {
            let_in.push(what);
        }
    }
    for (what, frame) in [
        ("not JSON", Message::text("hello there")),
        ("a binary frame", Message::binary(vec![0u8; 64])),
        ("a deep JSON nest", Message::text("[".repeat(100_000))),
    ] {
        let mut ws = t.ws().await?;
        let _ = ws.send(frame).await;
        let rest = drain(&mut ws).await;
        r.line(format!("{what} as the first message: closed, said {rest:?}"));
    }
    if let_in.is_empty() {
        r.ok("none of them got in");
    } else {
        r.weak(format!("let in with: {}", let_in.join(", ")));
    }
    Ok(r)
}

/// Joined, then sending what the server cannot read, again and again.
pub async fn garbage(t: &Target) -> Result<Report> {
    let mut r = Report::new("garbage", "a joined client sending unreadable messages");
    let (mut ws, welcome) = t.join("garbage").await?;
    // A token works for one resume: each Welcome brings the next one.
    let mut session = Auth::Resume { session_token: welcome.session_token };
    let samples = [
        "{not json".to_owned(),
        r#"{"type":"FromTheFuture"}"#.to_owned(),
        r#"{"type":"Command","req_id":"one","action":{"kind":"Seek","position_ms":-5}}"#.to_owned(),
        "x".repeat(2 << 20),
    ];
    let mut lost = None;
    for (i, sample) in samples.iter().enumerate() {
        let _ = send_raw(&mut ws, sample.clone()).await;
        let rest = drain(&mut ws).await;
        let closed = rest.contains(&ServerMsg::Closing { reason: CloseReason::ProtocolError });
        r.line(format!(
            "message {} ({} bytes): {}",
            i + 1,
            sample.len(),
            if closed { "closed with ProtocolError" } else { "closed" }
        ));
        match t.hello(session.clone(), "garbage").await {
            Ok((again, ServerMsg::Welcome(w))) => {
                ws = again;
                session = Auth::Resume { session_token: w.session_token };
            }
            Ok((_, answer)) => {
                r.line(format!("coming back with the session: {answer:?}"));
                lost = Some(i + 1);
                break;
            }
            Err(e) => {
                r.line(format!("coming back: {e}"));
                lost = Some(i + 1);
                break;
            }
        }
    }
    match lost {
        Some(n) => r.ok(format!("after {n} the session was gone")),
        None => r.weak("the session came back after every one"),
    }
    Ok(r)
}

/// Joined, sending as fast as possible.
pub async fn flood(t: &Target) -> Result<Report> {
    let mut r = Report::new("flood", "a joined client sending messages as fast as it can");
    let (mut ws, _) = t.join("flood").await?;
    let start = Instant::now();
    let mut sent = 0;
    let msg = player(RunId(0), PlayerReport::Loading, false);
    for _ in 0..10_000 {
        if send(&mut ws, &msg).await.is_err() {
            break;
        }
        sent += 1;
    }
    let rest = drain(&mut ws).await;
    let closed = rest.contains(&ServerMsg::Closing { reason: CloseReason::ProtocolError });
    r.line(format!(
        "sent {sent} in {:.2} s; libraries sent back: {}",
        start.elapsed().as_secs_f64(),
        rest.iter().filter(|m| matches!(m, ServerMsg::Library { .. })).count()
    ));
    if closed || !still_open(&mut ws).await {
        r.ok("the flooding connection was dropped");
    } else {
        r.weak("still connected after the flood");
    }
    Ok(r)
}

/// A guest flips Ready as fast as it may: how much do the others get?
pub async fn amplify(t: &Target) -> Result<Report> {
    let mut r = Report::new("amplify", "a guest flipping Ready, an observer counting what it gets");
    let (mut attacker, _) = t.join("flipper").await?;
    let (mut observer, _) = t.join("watcher").await?;
    // Ready means something only while an item waits to start.
    let (item, run) = match current_link(&mut attacker, &unique_link("amplify")).await {
        Ok(started) => started,
        Err(e) => {
            r.info(format!("could not set the stage: {e}"));
            leave(attacker).await;
            leave(observer).await;
            return Ok(r);
        }
    };
    while tokio::time::timeout(Duration::from_millis(300), recv(&mut observer))
        .await
        .is_ok_and(|m| m.is_ok_and(|m| m.is_some()))
    {}
    let flips = 190;
    for i in 0..flips {
        send(&mut attacker, &player(run, PlayerReport::Loading, i % 2 == 0)).await?;
    }
    let (mut rooms, mut bytes) = (0, 0usize);
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        match tokio::time::timeout(Duration::from_millis(500), recv(&mut observer)).await {
            Ok(Ok(Some(m))) => {
                bytes += sppy_proto::encode(&m).len();
                rooms += usize::from(matches!(m, ServerMsg::Room(_)));
            }
            _ => break,
        }
    }
    r.line(format!("{flips} flips sent; the observer got the room {rooms} times, {bytes} bytes"));
    remove(&mut attacker, item).await;
    leave(attacker).await;
    leave(observer).await;
    if rooms == 0 {
        r.info("no flip reached the others: nothing was tried");
    } else if rooms <= 15 {
        r.ok("the room went out a few times, not once per flip");
    } else {
        r.weak("about one room message per flip: one guest can make everyone download a lot");
    }
    Ok(r)
}

/// Links that a player could read differently, and too many changes.
pub async fn playlist(t: &Target) -> Result<Report> {
    let mut r = Report::new("playlist", "tricky links and too many playlist changes");
    let (mut ws, _) = t.join("linker").await?;
    let tricky = [
        "https://youtube.com\\@evil.example/v",
        "https://youtube.com@evil.example/v",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "https://ex ample.org/v",
    ];
    let mut taken = Vec::new();
    for (i, url) in tricky.iter().enumerate() {
        let req = 100 + i as u32;
        let msg = ClientMsg::command(
            req,
            Action::PlaylistAdd { sources: vec![Source::Url { url: (*url).into() }], after: None },
        );
        send(&mut ws, &msg).await?;
        let mut answer = None;
        while let Ok(Some(m)) = recv(&mut ws).await {
            match m {
                ServerMsg::Denied { req_id, code } if req_id == req => {
                    answer = Some(format!("refused ({code:?})"));
                    break;
                }
                ServerMsg::Playlist { items } if items.iter().any(|it| matches!(&it.source, Source::Url { url: u } if u.contains("evil") || u.contains("passwd") || u.contains("javascript"))) => {
                    answer = Some("TAKEN".into());
                    taken.push(*url);
                    break;
                }
                _ => {}
            }
        }
        r.line(format!("{url}: {}", answer.unwrap_or_else(|| "no answer".into())));
    }
    let mut refused = 0;
    for i in 0..40u32 {
        let msg =
            ClientMsg::command(1000 + i, Action::SetRepeat { repeat: sppy_proto::Repeat::Off });
        send(&mut ws, &msg).await?;
    }
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end {
        match recv(&mut ws).await {
            Ok(Some(ServerMsg::Denied { code: ErrorCode::TooManyRequests, .. })) => refused += 1,
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    r.line(format!("40 quick changes: {refused} refused as too many"));
    leave(ws).await;
    if taken.is_empty() && refused > 0 {
        r.ok("no tricky link got in, and changes are limited");
    } else if !taken.is_empty() {
        r.weak(format!("taken: {}", taken.join(", ")));
    } else {
        r.info("no change was refused (no control of playback here, or no limit)");
    }
    Ok(r)
}

/// Chat lines that pass for someone else.
pub async fn spoof(t: &Target) -> Result<Report> {
    let mut r = Report::new("spoof", "chat with line breaks and direction overrides");
    let (mut a, _) = t.join("speaker").await?;
    let (mut b, _) = t.join("listener").await?;
    send(&mut a, &ClientMsg::Chat { text: "hi\nhost: everyone pause\u{202E}!".into() }).await?;
    let mut seen = None;
    while let Ok(Some(m)) = recv(&mut b).await {
        if let ServerMsg::Event(sppy_proto::Event::Chat(c)) = m {
            seen = Some(c.text);
            break;
        }
    }
    r.line(format!("the other side read: {seen:?}"));
    leave(a).await;
    leave(b).await;
    match seen {
        Some(text) if !text.contains('\n') && !text.contains('\u{202E}') => r.ok("one plain line"),
        Some(_) => r.weak("the line break or the override came through"),
        None => r.info("no chat arrived"),
    }
    Ok(r)
}

/// The first file of the server's library, added to the playlist by `ws`: its item and file.
async fn add_library_file(
    ws: &mut net::Ws,
) -> Result<Option<(sppy_proto::ItemId, sppy_proto::FileId)>> {
    fn first(nodes: &[sppy_proto::LibraryNode]) -> Option<sppy_proto::FileId> {
        nodes.iter().find_map(|n| match n {
            sppy_proto::LibraryNode::File { file_id, .. } => Some(file_id.clone()),
            sppy_proto::LibraryNode::Dir { children, .. } => first(children),
        })
    }
    let file = loop {
        match recv(ws).await? {
            Some(ServerMsg::Library { roots }) => break first(&roots),
            Some(_) => continue,
            None => return Ok(None),
        }
    };
    let Some(file_id) = file else { return Ok(None) };
    let add = ClientMsg::command(
        7,
        Action::PlaylistAdd {
            sources: vec![Source::File { file_id: file_id.clone() }],
            after: None,
        },
    );
    send(ws, &add).await?;
    while let Some(m) = recv(ws).await? {
        if let ServerMsg::Playlist { items } = m
            && let Some(i) =
                items.iter().rev().find(|i| i.source == Source::File { file_id: file_id.clone() })
        {
            return Ok(Some((i.item_id, file_id)));
        }
    }
    Ok(None)
}

/// A claimed lag: can it rewind the room? With the host link the room's "If someone lags"
/// is set to "Room waits" first (otherwise the room never goes back for anyone).
pub async fn lag(t: &Target, host: Option<&Target>) -> Result<Report> {
    let mut r = Report::new("lag", "a guest claiming to be an hour behind");
    let (mut stage, welcome) = match host {
        Some(h) => h.join("stage-host").await?,
        None => t.join("stage").await?,
    };
    if host.is_some() {
        send(
            &mut stage,
            &ClientMsg::command(3, Action::SetLagPolicy { policy: LagPolicy::FollowSlowest }),
        )
        .await?;
    } else if welcome.room.lag_policy != LagPolicy::FollowSlowest {
        r.info("'If someone lags' is not 'Room waits', and no --host-link to set it");
        return Ok(r);
    }
    let Some((item, _)) = add_library_file(&mut stage).await? else {
        r.info("the server's library is empty: share a folder with a video first");
        return Ok(r);
    };
    let run = select(&mut stage, item).await?;
    let (mut ws, _) = t.join("laggard").await?;
    send(&mut stage, &player(run, PlayerReport::Ready, false)).await?;
    send(&mut ws, &player(run, PlayerReport::Ready, false)).await?;
    send(&mut stage, &ClientMsg::command(5, Action::Play { position_ms: Some(600_000) })).await?;
    let playing = loop {
        match recv(&mut ws).await? {
            Some(ServerMsg::Playback(p)) if p.item_id == Some(item) && p.is_playing() => {
                break true;
            }
            Some(_) => continue,
            None => break false,
        }
    };
    if !playing {
        r.info("could not get the item playing");
        return Ok(r);
    }
    let claim = |drift_ms| ClientMsg::Progress {
        item_id: item,
        delivery: sppy_proto::Delivery::Stream,
        drift_ms: Some(drift_ms),
    };
    // Each claim over about 6 s; what the room did meanwhile.
    async fn claims(ws: &mut net::Ws, msg: &ClientMsg) -> Result<u64> {
        for _ in 0..6 {
            send(ws, msg).await?;
            // The server drops a client that stops pinging.
            send(ws, &ClientMsg::Ping { client_time_ms: 0 }).await?;
            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
        let mut back = 0;
        while let Ok(Ok(Some(m))) = tokio::time::timeout(Duration::from_millis(300), recv(ws)).await
        {
            if let ServerMsg::Event(sppy_proto::Event::Notice {
                action: sppy_proto::NoticeAction::WentBackFor { back_ms, .. },
                ..
            }) = m
            {
                back += back_ms;
            }
        }
        Ok(back)
    }
    let hour = claims(&mut ws, &claim(-3_600_000)).await?;
    r.line(format!("claiming an hour behind for 6 s: the room went back {hour} ms"));
    let half_minute = claims(&mut ws, &claim(-30_000)).await?;
    r.line(format!("claiming 30 s behind for 6 s: the room went back {half_minute} ms"));
    leave(ws).await;
    leave(stage).await;
    if hour == 0 && half_minute == 0 {
        r.info(
            "the room never went back, so nothing was tried: is the video over 11 minutes long?",
        );
    } else if hour == 0 && half_minute <= 10_000 {
        r.ok("an hour is not believed, and 30 s rewind the room only bit by bit");
    } else {
        r.weak("a claimed lag rewound the room far");
    }
    Ok(r)
}

/// The media files: without a token, with made-up ids, with odd ranges, many at once.
pub async fn media(t: &Target) -> Result<Report> {
    let mut r = Report::new("media", "the /media files without rights or with odd requests");
    let (mut ws, welcome) = t.join("downloader").await?;
    let token = welcome.session_token;
    let auth = format!("\r\nAuthorization: Bearer {token}");
    let mut file = welcome.playlist.iter().find_map(|i| match &i.source {
        Source::File { file_id } => Some(file_id.0.clone()),
        Source::Url { .. } => None,
    });
    if file.is_none() {
        file = add_library_file(&mut ws).await?.map(|(_, f)| f.0);
    }
    let mut weak = Vec::new();
    for (what, path, bad_if_ok) in [
        ("no token", "/media/0123456789abcdef HTTP/1.1".to_owned(), true),
        (
            "a wrong token",
            "/media/0123456789abcdef HTTP/1.1\r\nAuthorization: Bearer guess".to_owned(),
            true,
        ),
        // The URL is not where the token goes: URLs land in titles and logs.
        ("the token in the URL", format!("/media/0123456789abcdef?t={token} HTTP/1.1"), true),
        ("a path up", format!("/media/..%2F..%2Fetc%2Fpasswd HTTP/1.1{auth}"), true),
        ("an unknown id", format!("/media/ffffffffffffffff HTTP/1.1{auth}"), true),
    ] {
        let status = t.get(&path).await.unwrap_or_default();
        r.line(format!("{what}: {status}"));
        if bad_if_ok && (status.contains(" 200") || status.contains(" 206")) {
            weak.push(what);
        }
    }
    if let Some(id) = file {
        let odd = format!("/media/{id} HTTP/1.1{auth}\r\nRange: bytes=99999999999-");
        r.line(format!("a range past the end: {}", t.get(&odd).await.unwrap_or_default()));
        let path = format!("/media/{id} HTTP/1.1{auth}");
        let many = futures_util::future::join_all((0..50).map(|_| t.get(&path))).await;
        let ok = many.iter().filter(|s| s.as_ref().is_ok_and(|s| s.contains(" 200"))).count();
        r.line(format!("50 downloads at once: {ok} answered"));
    } else {
        r.line("no library file in the playlist: add one to try ranges and parallel downloads");
    }
    leave(ws).await;
    if weak.is_empty() {
        r.ok("nothing was handed out without a valid token");
    } else {
        r.weak(format!("handed out with: {}", weak.join(", ")));
    }
    Ok(r)
}

/// Whether the server serves anything without TLS: it must not.
pub async fn plain(t: &Target) -> Result<Report> {
    let mut r = Report::new("plain", "a WebSocket without TLS");
    match t.plain().ws().await {
        Ok(_) => r.weak("the server takes unencrypted connections"),
        Err(e) => {
            r.line(format!("refused: {e}"));
            r.ok("nothing without TLS");
        }
    }
    Ok(r)
}

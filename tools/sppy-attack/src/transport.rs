//! Attacks below the room: WebSocket frames written by hand, connections from many
//! addresses, and whether a flood of strangers slows the room for those in it.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use sppy_proto::{Auth, ClientMsg, Event, ServerMsg};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::net::{self, Stream, Target, leave, recv, send, still_open};
use crate::report::Report;

const TEXT: u8 = 0x1;
const CONTINUATION: u8 = 0x0;
const PING: u8 = 0x9;

/// A client frame: masked, as a client's must be (unless `masked` is false).
fn frame(fin: bool, opcode: u8, payload: &[u8], masked: bool) -> Vec<u8> {
    let mut out = vec![if fin { 0x80 } else { 0 } | opcode];
    let mask_bit = if masked { 0x80 } else { 0 };
    match payload.len() {
        n if n < 126 => out.push(mask_bit | n as u8),
        n if n <= 0xffff => {
            out.push(mask_bit | 126);
            out.extend((n as u16).to_be_bytes());
        }
        n => {
            out.push(mask_bit | 127);
            out.extend((n as u64).to_be_bytes());
        }
    }
    if masked {
        let key = [0x12, 0x34, 0x56, 0x78];
        out.extend(key);
        out.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
    } else {
        out.extend(payload);
    }
    out
}

/// One server frame: its opcode and payload; `None` once the connection is closed.
async fn read_frame(s: &mut Box<dyn Stream>) -> Option<(u8, Vec<u8>)> {
    let mut head = [0u8; 2];
    s.read_exact(&mut head).await.ok()?;
    let len = match head[1] & 0x7f {
        126 => {
            let mut b = [0u8; 2];
            s.read_exact(&mut b).await.ok()?;
            u64::from(u16::from_be_bytes(b))
        }
        127 => {
            let mut b = [0u8; 8];
            s.read_exact(&mut b).await.ok()?;
            u64::from_be_bytes(b)
        }
        n => u64::from(n),
    };
    let mut payload = vec![0u8; usize::try_from(len).ok().filter(|n| *n <= 16 << 20)?];
    s.read_exact(&mut payload).await.ok()?;
    Some((head[0] & 0x0f, payload))
}

/// A WebSocket opened by hand, so that any frame can be written on it.
async fn raw_ws(t: &Target) -> Result<Box<dyn Stream>> {
    let mut s = t.stream().await?;
    let request = format!(
        "GET /ws HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: c3BweS1hdHRhY2stZnJhbWVz\r\nSec-WebSocket-Version: 13\r\n\r\n",
        t.addr.host
    );
    s.write_all(request.as_bytes()).await?;
    let mut answer = Vec::new();
    let mut byte = [0u8; 1];
    while !answer.ends_with(b"\r\n\r\n") {
        if answer.len() > 8192 || s.read_exact(&mut byte).await.is_err() {
            bail!("no WebSocket handshake");
        }
        answer.push(byte[0]);
    }
    if !answer.starts_with(b"HTTP/1.1 101") {
        bail!(
            "the server answered {}",
            String::from_utf8_lossy(&answer).lines().next().unwrap_or("")
        );
    }
    Ok(s)
}

/// A hand-made WebSocket that has joined the room, and its session token.
async fn raw_join(t: &Target, nickname: &str) -> Result<(Box<dyn Stream>, String)> {
    let mut s = raw_ws(t).await?;
    let hello = sppy_proto::encode(&net::hello(Auth::Invite { token: t.token.clone() }, nickname));
    s.write_all(&frame(true, TEXT, hello.as_bytes(), true)).await?;
    loop {
        let Some((op, payload)) =
            tokio::time::timeout(net::ANSWER, read_frame(&mut s)).await.ok().flatten()
        else {
            bail!("closed before the Welcome");
        };
        if op != TEXT {
            continue;
        }
        match sppy_proto::decode_server(&String::from_utf8_lossy(&payload)) {
            Ok(ServerMsg::Welcome(w)) => return Ok((s, w.session_token)),
            Ok(ServerMsg::Reject { code, .. }) => bail!("not let in: {code:?}"),
            _ => continue,
        }
    }
}

/// Come back with `session_token` and leave for good: a connection the server cut keeps
/// its place in the room for a while, and a few of them fill the room.
pub async fn free_place(t: &Target, session_token: String) {
    if let Ok((ws, ServerMsg::Welcome(_))) = t.hello(Auth::Resume { session_token }, "x").await {
        leave(ws).await;
    }
}

/// Whether the server closes the connection within `wait`, reading whatever comes first.
async fn closed_within(s: &mut Box<dyn Stream>, wait: Duration) -> bool {
    let end = Instant::now() + wait;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, s.read(&mut buf)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return true,
            Ok(Ok(_)) => continue,
            Err(_) => return false,
        }
    }
}

/// Frames a library would never write: each must cost the connection, not the server.
pub async fn frames(t: &Target) -> Result<Report> {
    let mut r = Report::new("frames", "WebSocket frames written by hand");
    let mut kept = Vec::new();
    let mut not_run = 0;
    // Frames after which the server must close the connection.
    let closing: Vec<(&str, Vec<u8>)> = vec![
        ("a frame that says it is 4 EiB long", {
            let mut f = vec![0x81, 0x80 | 127];
            f.extend((1u64 << 62).to_be_bytes());
            f.extend([0x12, 0x34, 0x56, 0x78]);
            f
        }),
        ("a message in 64 KiB fragments, 1.25 MiB in all", {
            let chunk = vec![b' '; 64 * 1024];
            let mut f = frame(false, TEXT, &chunk, true);
            for i in 1..20 {
                f.extend(frame(i == 19, CONTINUATION, &chunk, true));
            }
            f
        }),
        ("2000 pings of the WebSocket itself", {
            (0..2000).flat_map(|_| frame(true, PING, &[7u8; 125], true)).collect()
        }),
        ("an unmasked frame", frame(true, TEXT, b"{\"type\":\"Report\",\"run\":0,\"player\":{\"kind\":\"Loading\"},\"ready\":false}", false)),
        ("a reserved opcode", frame(true, 0x3, b"x", true)),
        ("a reserved bit set", {
            let mut f = frame(true, TEXT, b"{\"type\":\"Report\",\"run\":0,\"player\":{\"kind\":\"Loading\"},\"ready\":false}", true);
            f[0] |= 0x40;
            f
        }),
        ("text that is not UTF-8", frame(true, TEXT, &[0xff, 0xfe, 0xfd], true)),
        ("a continuation with nothing to continue", frame(true, CONTINUATION, b"x", true)),
    ];
    for (i, (what, bytes)) in closing.into_iter().enumerate() {
        let (mut s, token) = match raw_join(t, &format!("frames-{i}")).await {
            Ok(joined) => joined,
            Err(e) => {
                r.line(format!("{what}: could not join first ({e})"));
                not_run += 1;
                continue;
            }
        };
        let start = Instant::now();
        // The server may close before all of it is written.
        let _ = s.write_all(&bytes).await;
        let closed = closed_within(&mut s, Duration::from_secs(3)).await;
        r.line(format!(
            "{what}: {}",
            if closed {
                format!("closed after {} ms", start.elapsed().as_millis())
            } else {
                "STILL OPEN after 3 s".to_owned()
            }
        ));
        if !closed {
            kept.push(what);
        }
        drop(s);
        free_place(t, token).await;
    }
    // The check itself: a proper message must not cost the connection.
    match raw_join(t, "frames-proper").await {
        Ok((mut s, token)) => {
            let _ = s
                .write_all(&frame(true, TEXT, b"{\"type\":\"Ping\",\"client_time_ms\":5}", true))
                .await;
            let closed = closed_within(&mut s, Duration::from_secs(1)).await;
            r.line(format!(
                "for comparison, a proper message: {}",
                if closed { "CLOSED (the checks above prove nothing)" } else { "still open" }
            ));
            if closed {
                kept.push("nothing: even a proper message closed the connection");
            }
            drop(s);
            free_place(t, token).await;
        }
        Err(e) => {
            r.line(format!("a proper message: could not join first ({e})"));
            not_run += 1;
        }
    }
    // Legal, only costly: a small message in 200 000 one-byte fragments.
    match raw_join(t, "frames-tiny").await {
        Ok((mut s, token)) => {
            let text =
                format!("{{\"type\":\"Ping\",\"client_time_ms\":77}}{}", " ".repeat(200_000));
            let bytes = text.as_bytes();
            let mut all = frame(false, TEXT, &bytes[..1], true);
            for (i, b) in bytes.iter().enumerate().skip(1) {
                all.extend(frame(
                    i == bytes.len() - 1,
                    CONTINUATION,
                    std::slice::from_ref(b),
                    true,
                ));
            }
            let start = Instant::now();
            let _ = s.write_all(&all).await;
            let answered = tokio::time::timeout(Duration::from_secs(15), async {
                while let Some((op, payload)) = read_frame(&mut s).await {
                    if op == TEXT && String::from_utf8_lossy(&payload).contains("\"Pong\"") {
                        return true;
                    }
                }
                false
            })
            .await;
            r.line(format!(
                "a 200 KB message in one-byte fragments ({} KB on the wire): {}",
                all.len() / 1000,
                match answered {
                    Ok(true) => format!("answered after {:.2} s", start.elapsed().as_secs_f64()),
                    Ok(false) => "closed".to_owned(),
                    Err(_) => "NO ANSWER in 15 s".to_owned(),
                }
            ));
            if answered.is_err() {
                kept.push("one-byte fragments");
            }
            drop(s);
            free_place(t, token).await;
        }
        Err(e) => {
            r.line(format!("one-byte fragments: could not join first ({e})"));
            not_run += 1;
        }
    }
    if !kept.is_empty() {
        r.weak(format!("the server put up with: {}", kept.join(", ")));
    } else if not_run > 0 {
        r.info(format!("{not_run} of the checks could not join, so they prove nothing"));
    } else {
        r.ok("every odd frame cost its own connection");
    }
    Ok(r)
}

/// The server's address on this machine, if it is on this machine (127.x.x.x).
fn loopback(t: &Target) -> Option<SocketAddr> {
    let ip = match t.addr.host.as_str() {
        "localhost" => Ipv4Addr::LOCALHOST,
        host => host.parse::<Ipv4Addr>().ok().filter(Ipv4Addr::is_loopback)?,
    };
    Some(SocketAddr::from((ip, t.addr.port)))
}

/// Connections from many addresses that never show a token: someone with a link must
/// still get in, and those in the room must stay. Only against a server on this machine,
/// where any of 127.0.0.0/8 can be the sender.
pub async fn crowd(t: &Target, addresses: u8, each: usize) -> Result<Report> {
    let mut r = Report::new("crowd", "idle connections from many addresses at once");
    let Some(server) = loopback(t) else {
        r.info("needs many addresses: run it on the server's machine against 127.0.0.1");
        return Ok(r);
    };
    let (mut member, _) = t.join("crowd-member").await?;
    let mut held = Vec::new();
    let mut refused = 0;
    for n in 0..addresses {
        let from = SocketAddr::from(([127, 0, 0, 2 + n], 0));
        for _ in 0..each {
            let socket = tokio::net::TcpSocket::new_v4()?;
            socket.bind(from)?;
            match socket.connect(server).await {
                Ok(s) => held.push(s),
                Err(_) => refused += 1,
            }
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let open = held
        .iter()
        .filter(|s| {
            let mut b = [0u8; 1];
            matches!(s.try_read(&mut b), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
        })
        .count();
    r.line(format!(
        "{} connections from {addresses} addresses ({refused} refused at once); the server holds {open}",
        held.len() + refused
    ));
    let stayed = still_open(&mut member).await;
    let start = Instant::now();
    let late = tokio::time::timeout(Duration::from_secs(10), t.join("crowd-late")).await;
    let got_in = matches!(late, Ok(Ok(_)));
    r.line(format!(
        "meanwhile: the member {}; someone with the link {}",
        if stayed { "is still in" } else { "WAS DROPPED" },
        if got_in {
            format!("got in after {} ms", start.elapsed().as_millis())
        } else {
            "COULD NOT GET IN".to_owned()
        }
    ));
    if let Ok(Ok((ws, _))) = late {
        leave(ws).await;
    }
    drop(held);
    leave(member).await;
    if stayed && got_in {
        r.ok("strangers from many addresses kept no one out");
    } else {
        r.weak("strangers from many addresses kept the room's people out");
    }
    Ok(r)
}

/// Strangers' Hellos with wrong tokens, as fast as they come: do they slow the room for
/// those in it? (Every room's messages go through one task.)
pub async fn hub_stall(t: &Target, seconds: u64) -> Result<Report> {
    let mut r = Report::new("hub-stall", "wrong tokens as fast as they go, while a member chats");
    let (mut member, _) = t.join("stall-timer").await?;
    async fn echo(ws: &mut net::Ws, n: usize) -> Option<Duration> {
        let text = format!("probe {n}");
        let start = Instant::now();
        send(ws, &ClientMsg::Chat { text: text.clone() }).await.ok()?;
        while let Ok(Some(m)) = recv(ws).await {
            if let ServerMsg::Event(Event::Chat(c)) = &m
                && c.text == text
            {
                return Some(start.elapsed());
            }
        }
        None
    }
    let mut before = Vec::new();
    for n in 0..3 {
        before.extend(echo(&mut member, n).await);
        tokio::time::sleep(Duration::from_millis(1100)).await;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let tries = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for task in 0..8 {
        let (t, stop, tries) = (t.clone(), stop.clone(), tries.clone());
        tasks.push(tokio::spawn(async move {
            let mut i = 0u64;
            while !stop.load(Ordering::Relaxed) {
                i += 1;
                let token = format!("wrong{task}x{i:040}");
                // Only those the server read and refused: one it closed at once (too many
                // from this address) cost it nothing.
                if let Ok((_, ServerMsg::Reject { .. })) =
                    t.hello(Auth::Invite { token }, "stranger").await
                {
                    tries.fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }
    let start = Instant::now();
    let mut during = Vec::new();
    let mut n = 3;
    while start.elapsed() < Duration::from_secs(seconds) {
        let _ = send(&mut member, &ClientMsg::Ping { client_time_ms: 0 }).await;
        match echo(&mut member, n).await {
            Some(d) => during.push(d),
            None => break,
        }
        n += 1;
        tokio::time::sleep(Duration::from_millis(1100)).await;
    }
    stop.store(true, Ordering::Relaxed);
    for task in tasks {
        let _ = task.await;
    }
    let hellos = tries.load(Ordering::Relaxed);
    let max = |v: &[Duration]| v.iter().max().map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
    let (calm, busy) = (max(&before), max(&during));
    r.line(format!(
        "{hellos} wrong Hellos in {seconds} s ({:.0}/s)",
        hellos as f64 / start.elapsed().as_secs_f64()
    ));
    r.line(format!("the member's chat came back within {calm:.1} ms before, {busy:.1} ms during"));
    let alive = still_open(&mut member).await;
    leave(member).await;
    if !alive || during.is_empty() {
        r.weak("the member lost the room during the flood");
    } else if busy > 1000.0 && busy > calm * 10.0 {
        r.weak(format!("the room slowed from {calm:.0} ms to {busy:.0} ms for its members"));
    } else {
        r.ok("the room kept its pace for its members");
    }
    Ok(r)
}

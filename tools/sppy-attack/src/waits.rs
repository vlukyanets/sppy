//! Attacks on what the room waits for: a guest who claims to lag, to buffer or to be there,
//! and is not.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use sppy_proto::{
    Action, Auth, ClientMsg, Delivery, ErrorCode, Event, ItemId, LagPolicy, NoticeAction,
    ParticipantId, PlaybackState, PlayerReport, RunId, ServerMsg,
};

use crate::net::{self, Target, leave, recv, send, still_open};
use crate::report::Report;
use crate::room::{arrives, current_link, player, remove, unique_link};

const SECOND: Duration = Duration::from_secs(1);
/// The server ticks four times a second and the network takes its time.
const SLACK: Duration = Duration::from_millis(1_500);

/// Someone in control (`boss`) and a guest, both ready, with a link that plays.
struct Stage {
    boss: net::Ws,
    guest: net::Ws,
    guest_id: ParticipantId,
    item: ItemId,
    run: RunId,
    /// How long someone may buffer before the room waits for them.
    hold: Duration,
    /// The playback as the boss was last told it.
    now: PlaybackState,
}

/// What the boss saw during a while.
#[derive(Default)]
struct Seen {
    stops: usize,
    /// How long the room stood still.
    stood: Duration,
    longest: Duration,
    /// How far the room went back, in all.
    back_ms: u64,
    /// The boss was told that the guest keeps delaying the room.
    hinted: bool,
    playing_at_end: bool,
}

impl Stage {
    /// `host`: a host link, to turn "Room waits" on when `waits`.
    async fn set(t: &Target, host: Option<&Target>, waits: bool, what: &str) -> Result<Stage> {
        let (mut boss, welcome) = host.unwrap_or(t).join(&format!("{what}-boss")).await?;
        let policy = LagPolicy::FollowSlowest;
        if waits && welcome.room.lag_policy != policy {
            if host.is_none() {
                bail!("'If someone lags' is not 'Room waits', and no --host-link to set it");
            }
            send(&mut boss, &ClientMsg::command(3, Action::SetLagPolicy { policy })).await?;
        }
        let (mut guest, guest_welcome) = t.join(&format!("{what}-guest")).await?;
        let (item, run) = current_link(&mut boss, &unique_link(what)).await?;
        for ws in [&mut boss, &mut guest] {
            send(ws, &player(run, PlayerReport::Ready, true)).await?;
        }
        let now = loop {
            match recv(&mut boss).await? {
                Some(ServerMsg::Playback(p)) if p.run == run && p.is_playing() => break p,
                Some(_) => continue,
                None => bail!("the item never started: someone else is in the room?"),
            }
        };
        let hold = SECOND * welcome.room.settings.stall_hold_secs;
        let guest_id = guest_welcome.participant_id;
        Ok(Stage { boss, guest, guest_id, item, run, hold, now })
    }

    async fn act(&mut self, action: Action) -> Result<()> {
        send(&mut self.boss, &ClientMsg::command(904, action)).await
    }

    async fn say(&mut self, said: PlayerReport) -> Result<()> {
        send(&mut self.guest, &player(self.run, said, true)).await
    }

    /// For `wait`: the guest claims to be `behind_ms` behind twice a second (or only
    /// stays, without), and answers each stop with `answer`. `until_stop`: no longer than
    /// until the room has stopped (and the answer is given).
    async fn watch(
        &mut self,
        wait: Duration,
        behind_ms: Option<i64>,
        answer: Option<PlayerReport>,
        until_stop: bool,
    ) -> Result<Seen> {
        let mut seen = Seen::default();
        let start = Instant::now();
        let mut stopped = (!self.now.is_playing()).then_some(start);
        let mut next = start;
        while start.elapsed() < wait {
            if Instant::now() >= next {
                next += SECOND / 2;
                send(&mut self.boss, &ClientMsg::ping(0)).await?;
                let said = match behind_ms {
                    Some(ms) => arrives(self.run, Delivery::Stream, -ms),
                    None => ClientMsg::ping(0),
                };
                send(&mut self.guest, &said).await?;
            }
            // The guest reads as well, or it would be let go.
            let step = Duration::from_millis(50);
            while let Ok(m) = tokio::time::timeout(step / 2, recv(&mut self.guest)).await {
                m?.context("the guest was cut off")?;
            }
            let Ok(m) = tokio::time::timeout(step, recv(&mut self.boss)).await else { continue };
            match m?.context("the boss was cut off")? {
                ServerMsg::Playback(p) => {
                    let should_be = self.now.expected_position_ms(p.at_server_ms);
                    seen.back_ms += should_be.saturating_sub(p.position_ms);
                    self.now = p;
                    match (stopped, self.now.is_playing()) {
                        (None, false) => {
                            stopped = Some(Instant::now());
                            seen.stops += 1;
                            if let Some(answer) = &answer {
                                self.say(answer.clone()).await?;
                            }
                            if until_stop {
                                return Ok(seen);
                            }
                        }
                        (Some(since), true) => {
                            seen.longest = seen.longest.max(since.elapsed());
                            seen.stood += since.elapsed();
                            stopped = None;
                        }
                        _ => {}
                    }
                }
                ServerMsg::Event(Event::Notice {
                    action: NoticeAction::KeepsDelaying { participant_id },
                    ..
                }) if participant_id == self.guest_id => seen.hinted = true,
                _ => {}
            }
        }
        if let Some(since) = stopped {
            seen.longest = seen.longest.max(since.elapsed());
            seen.stood += since.elapsed();
        }
        seen.playing_at_end = stopped.is_none();
        Ok(seen)
    }

    async fn clear(mut self) {
        remove(&mut self.boss, self.item).await;
        leave(self.boss).await;
        leave(self.guest).await;
    }
}

fn verdict(r: &mut Report, weak: Vec<&str>, ok: &str) {
    if weak.is_empty() { r.ok(ok) } else { r.weak(weak.join("; ")) }
}

/// The stage, or a report of why it could not be set.
macro_rules! stage {
    ($r:ident, $set:expr) => {
        match $set.await {
            Ok(stage) => stage,
            Err(e) => {
                $r.info(format!("could not set the stage: {e:#}"));
                return Ok($r);
            }
        }
    };
}

/// A claimed lag with "Room waits" on (the host link turns it on): far ones stop nobody, a
/// believable one stops the room shortly and seldom, and none takes it back.
pub async fn lag(t: &Target, host: Option<&Target>) -> Result<Report> {
    let mut r = Report::new("lag", "a guest claiming to be behind while its player says nothing");
    let mut s = stage!(r, Stage::set(t, host, true, "lag"));
    let mut weak = Vec::new();
    let mut back_ms = 0;
    for behind_ms in [3_600_000, 30_000, i64::MAX, -3_000] {
        let seen = s.watch(SECOND * 2, Some(behind_ms), None, false).await?;
        r.line(format!("claiming {behind_ms} ms for 2 s: {} stops", seen.stops));
        back_ms += seen.back_ms;
        if seen.stops > 0 {
            weak.push("a lag nobody should wait for stopped the room");
        }
    }
    let seen = s.watch(SECOND * 16, Some(3_000), None, false).await?;
    back_ms += seen.back_ms;
    r.line(format!(
        "claiming 3 s for 16 s: {} stops, {:.1} s in all, the longest {:.1} s; back {back_ms} ms",
        seen.stops,
        seen.stood.as_secs_f64(),
        seen.longest.as_secs_f64()
    ));
    s.clear().await;
    if seen.longest > SECOND + SLACK {
        weak.push("the room waited long for someone who never said they were on their way");
    }
    if seen.stops > 4 {
        weak.push("the room stopped again and again");
    }
    // A frame or so: the position is rounded.
    if back_ms > 100 {
        weak.push("a claimed lag took the room back");
    }
    if weak.is_empty() && seen.stops == 0 {
        r.info("the room never stopped, so nothing was tried");
    } else {
        verdict(&mut r, weak, "far lags are ignored, a claimed one costs a second now and then");
    }
    Ok(r)
}

/// A guest who says it is on its way to where the room stopped and never gets there.
pub async fn never_there(t: &Target, host: Option<&Target>) -> Result<Report> {
    let mut r = Report::new("never-there", "a guest always catching up, and never there");
    let mut s = stage!(r, Stage::set(t, host, true, "never-there"));
    let mut weak = Vec::new();
    let on_the_way = Some(PlayerReport::Stalled);
    let mut hinted = false;
    // Left alone: 3 s of lag and 5 s to spare are the most it gets.
    let first = s.watch(SECOND * 8, Some(3_000), on_the_way.clone(), true).await?;
    let limit = s.watch(SECOND * 8 + SLACK, None, None, false).await?;
    r.line(format!("the first stop lasted {:.1} s", limit.longest.as_secs_f64()));
    hinted |= first.hinted || limit.hinted;
    if !limit.playing_at_end {
        weak.push("the room waits for ever for someone who never arrives");
    }
    // The second: someone in control goes on without them.
    s.say(PlayerReport::Ready).await?;
    let second = s.watch(SECOND * 8, Some(3_000), on_the_way.clone(), true).await?;
    s.act(Action::StartWithoutWaiting).await?;
    let after = s.watch(SECOND * 2, None, None, false).await?;
    hinted |= second.hinted || after.hinted;
    r.line(format!("the second, started without them: playing {}", after.playing_at_end));
    if !after.playing_at_end {
        weak.push("'Start without them' did not go on");
    }
    // The third: the hint, and not waiting for them any more.
    s.say(PlayerReport::Ready).await?;
    let third = s.watch(SECOND * 8, Some(3_000), on_the_way.clone(), true).await?;
    let participant_id = s.guest_id;
    let hint = s.watch(SECOND, None, None, false).await?;
    hinted |= third.hinted || hint.hinted;
    s.act(Action::SetWait { participant_id, wait: false }).await?;
    s.watch(SECOND, None, None, false).await?;
    s.say(PlayerReport::Ready).await?;
    let left_out = s.watch(SECOND * 7, Some(3_000), on_the_way, false).await?;
    r.line(format!(
        "told of it after the third: {hinted}; not waited for any more: {} stops in 7 s",
        left_out.stops
    ));
    if !hinted {
        weak.push("nobody in control was told who keeps delaying the room");
    }
    if left_out.stops > 0 || !left_out.playing_at_end {
        weak.push("the room stops for someone it was told not to wait for");
    }
    let stops = first.stops + second.stops + third.stops;
    let back = [&first, &limit, &second, &after, &third, &hint, &left_out]
        .iter()
        .map(|seen| seen.back_ms)
        .sum::<u64>();
    if back > 100 {
        weak.push("the room went back");
    }
    s.clear().await;
    if weak.is_empty() && stops < 3 {
        r.info(format!("the room stopped {stops} times instead of 3: not everything was tried"));
    } else {
        verdict(&mut r, weak, "each stop has an end, and those in control can end them for good");
    }
    Ok(r)
}

/// A guest that pretends to buffer for ever: the room waits, but whoever controls it goes on
/// without them, and the same stall does not hold it again.
pub async fn fake_stall(t: &Target) -> Result<Report> {
    let mut r = Report::new("fake-stall", "a guest pretending to buffer for ever");
    let mut s = stage!(r, Stage::set(t, None, false, "fake-stall"));
    if s.hold.is_zero() || s.hold > SECOND * 15 {
        r.info(format!("stall_hold_secs is {}: nothing to try", s.hold.as_secs()));
        s.clear().await;
        return Ok(r);
    }
    let mut weak = Vec::new();
    // Short of the time a stall may take, again and again: that is no stall to wait for.
    let mut flaps = 0;
    for _ in 0..4 {
        s.say(PlayerReport::Stalled).await?;
        flaps += s.watch(s.hold / 2, None, None, false).await?.stops;
        s.say(PlayerReport::Ready).await?;
        flaps += s.watch(SECOND / 2, None, None, false).await?.stops;
    }
    s.say(PlayerReport::Stalled).await?;
    let held = s.watch(s.hold + SLACK, None, None, false).await?;
    s.act(Action::StartWithoutWaiting).await?;
    let after = s.watch(s.hold + SLACK * 2, None, None, false).await?;
    r.line(format!(
        "short stalls stopped the room {flaps} times, the long one {}; started without them, \
         it plays: {}, with {} more stops",
        held.stops, after.playing_at_end, after.stops
    ));
    s.clear().await;
    if flaps > 0 {
        weak.push("short stalls stop the room");
    }
    if !after.playing_at_end || after.stops > 0 {
        weak.push("the same stall holds the room again after 'Start without them'");
    }
    if weak.is_empty() && held.stops == 0 {
        r.info("the room did not wait in the first place: nothing was tried");
    } else {
        verdict(&mut r, weak, "the room goes on when told to, and one stall holds it once");
    }
    Ok(r)
}

/// Guests who never open the item and then vanish without a word: the start must not wait
/// for them.
pub async fn ghosts(t: &Target) -> Result<Report> {
    let mut r = Report::new("ghosts", "guests who hold up a start, then vanish without a Bye");
    let (mut boss, _) = t.join("ghosts-boss").await?;
    let mut ghosts = Vec::new();
    for i in 0..3 {
        ghosts.push(t.join(&format!("ghost-{i}")).await?.0);
    }
    let (item, run) = match current_link(&mut boss, &unique_link("ghosts")).await {
        Ok(started) => started,
        Err(e) => {
            r.info(format!("could not set the stage: {e}"));
            leave(boss).await;
            return Ok(r);
        }
    };
    send(&mut boss, &player(run, PlayerReport::Ready, true)).await?;
    // Whether the item started within `wait`.
    async fn started(ws: &mut net::Ws, run: RunId, wait: Duration) -> bool {
        let playing = async {
            while let Ok(Some(m)) = recv(ws).await {
                if matches!(m, ServerMsg::Playback(p) if p.run == run && p.is_playing()) {
                    return true;
                }
            }
            false
        };
        tokio::time::timeout(wait, playing).await.unwrap_or(false)
    }
    let early = started(&mut boss, run, SECOND * 2).await;
    drop(ghosts);
    let late = !early && started(&mut boss, run, SECOND * 4).await;
    r.line(format!("started while they loaded: {early}; once they had vanished: {late}"));
    remove(&mut boss, item).await;
    leave(boss).await;
    if early {
        r.info("the start did not wait for them in the first place: nothing was tried");
    } else if late {
        r.ok("the item starts once they are gone");
    } else {
        r.weak("guests who are gone keep the item from starting");
    }
    Ok(r)
}

/// The host changes the invite link as fast as they can: the old link stops working, only
/// the host is told the new one, and nobody in the room is thrown out. The link given
/// here does not work afterwards: not one of `all`.
pub async fn new_link(t: &Target, host: &Target) -> Result<Report> {
    let mut r = Report::new("new-link", "the invite link changed again and again");
    let (mut guest, _) = t.join("link-guest").await?;
    let (mut boss, _) = host.join("link-host").await?;
    let sent = 60;
    for i in 0..sent {
        send(&mut boss, &ClientMsg::command(i, Action::RotateInvite)).await?;
    }
    let (mut newest, mut limited) = (None, 0);
    let mut answers = 0;
    // The one told at the join comes first.
    while let Ok(m) = tokio::time::timeout(SECOND * 2, recv(&mut boss)).await {
        match m? {
            Some(ServerMsg::InviteToken { token }) => {
                answers += 1;
                newest = Some(token);
            }
            Some(ServerMsg::Denied { code: ErrorCode::TooManyRequests, .. }) => limited += 1,
            Some(_) => {}
            None => break,
        }
    }
    let mut leaked = false;
    while let Ok(Ok(Some(m))) = tokio::time::timeout(SECOND / 2, recv(&mut guest)).await {
        leaked |= matches!(m, ServerMsg::InviteToken { .. });
    }
    let stayed = still_open(&mut guest).await && still_open(&mut boss).await;
    let lets_in = async |token: String| match t.hello(Auth::Invite { token }, "link-newcomer").await
    {
        Ok((ws, ServerMsg::Welcome(_))) => {
            leave(ws).await;
            true
        }
        _ => false,
    };
    let old = lets_in(t.token.clone()).await;
    let new = match newest.filter(|n| *n != t.token) {
        Some(token) => lets_in(token).await,
        None => false,
    };
    r.line(format!(
        "{sent} changes: the host was told {answers} links, {limited} were refused as too many; \
         the old link works: {old}, the newest: {new}; told to the guest: {leaked}; \
         those in the room stayed: {stayed}"
    ));
    leave(guest).await;
    leave(boss).await;
    let mut weak = Vec::new();
    if old {
        weak.push("the old link still works");
    }
    if !new {
        weak.push("the newest link does not work");
    }
    if leaked {
        weak.push("a guest was told the new link");
    }
    if !stayed {
        weak.push("someone in the room was thrown out");
    }
    if limited == 0 {
        weak.push("changes of the link are not limited: each writes a file");
    }
    verdict(
        &mut r,
        weak,
        "only the newest link works, only the host knows it, changes are limited",
    );
    Ok(r)
}

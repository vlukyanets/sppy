//! WebSocket connection to the server: handshake, clock pings, reconnect with resume (spec §7.1).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use sppy_proto::{
    Auth, ClientMsg, CloseReason, ErrorCode, PROTOCOL_VERSION, ServerMsg, Telemetry, Welcome,
    decode_server, encode,
};
use sppy_sync::ClockEstimator;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::link::ServerAddress;

const BACKOFF_MS: [u64; 5] = [500, 1000, 2000, 5000, 10_000];
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const PING_BURST: u32 = 5;
const PING_BURST_INTERVAL: Duration = Duration::from_millis(100);
const PING_INTERVAL: Duration = Duration::from_secs(2);
/// No pong for this long means the link is dead (e.g. after laptop sleep).
const PONG_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a taken nickname is retried (default resume grace is 60 s).
const NICKNAME_RETRY: Duration = Duration::from_secs(90);

pub use sppy_client_machine::api::AuthToken;

#[derive(Debug, Clone, PartialEq)]
pub enum ConnEvent {
    Connected {
        welcome: Welcome,
        /// Back in the same seat with the session token (which the welcome replaces), not
        /// a new join.
        resumed: bool,
    },
    Message(ServerMsg),
    /// A live connection dropped; reconnect attempts follow.
    Disconnected {
        reason: String,
    },
    /// About to retry (1-based attempt number).
    Reconnecting {
        attempt: u32,
        reason: String,
        /// The server answered, but does not let us in yet; `None`: it was not reached.
        refused: Option<ErrorCode>,
    },
    /// The server refused us for good (bad token, version mismatch, …); the task stops.
    Rejected {
        code: ErrorCode,
        message: String,
    },
}

/// The session token media requests carry. The connection puts each new one in place
/// before it says anything on the connection the welcome came on, which ends the token
/// before it: whoever reads media with it (the relay) never holds a dead one, however busy
/// the session is.
#[derive(Debug, Clone, Default)]
pub struct SessionToken(Arc<std::sync::RwLock<Option<String>>>);

impl SessionToken {
    pub fn set(&self, token: Option<String>) {
        *self.0.write().expect("session token") = token;
    }

    pub fn get(&self) -> Option<String> {
        self.0.read().expect("session token").clone()
    }
}

pub struct ConnectionHandle {
    /// Requests to the server. Dropping it ends the connection with `Bye`.
    pub tx: mpsc::UnboundedSender<ClientMsg>,
    /// What the next ping tells of the item. Each value goes out once: the server would
    /// take an old drift told again for one measured now.
    pub telemetry: watch::Sender<Option<Telemetry>>,
    pub events: mpsc::UnboundedReceiver<ConnEvent>,
    pub clock: Arc<Mutex<ClockEstimator>>,
    pub epoch: Instant,
    pub session_token: SessionToken,
}

impl ConnectionHandle {
    /// Local monotonic milliseconds (the clock estimator's local time base).
    pub fn local_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// Current server time, once at least one ping came back.
    pub fn server_now_ms(&self) -> Option<u64> {
        self.clock.lock().expect("clock").to_server_ms(self.local_ms())
    }
}

pub fn spawn_connection(
    addr: ServerAddress,
    auth: AuthToken,
    nickname: String,
) -> ConnectionHandle {
    spawn_connection_at(addr, auth, nickname, Instant::now())
}

/// Like [`spawn_connection`], with the local time base shared with the caller.
pub fn spawn_connection_at(
    addr: ServerAddress,
    auth: AuthToken,
    nickname: String,
    epoch: Instant,
) -> ConnectionHandle {
    let (tx, out_rx) = mpsc::unbounded_channel();
    let (ev_tx, events) = mpsc::unbounded_channel();
    let (telemetry, telemetry_rx) = watch::channel(None);
    let clock = Arc::new(Mutex::new(ClockEstimator::new()));
    let session_token = SessionToken::default();
    let ctx = Ctx {
        addr,
        auth,
        nickname,
        out_rx,
        telemetry: telemetry_rx,
        ev_tx,
        clock: clock.clone(),
        epoch,
        session: None,
        session_token: session_token.clone(),
        nickname_taken_since: None,
    };
    tokio::spawn(ctx.run());
    ConnectionHandle { tx, telemetry, events, clock, epoch, session_token }
}

/// The last value, unless a ping told it already.
fn untold(rx: &mut watch::Receiver<Option<Telemetry>>) -> Option<Telemetry> {
    if rx.has_changed().unwrap_or(false) { rx.borrow_and_update().clone() } else { None }
}

enum Outcome {
    UserQuit,
    Final,
    RetryNow,
    Dropped(String),
    Failed(String),
    /// Refused for now: it lets us in a little later.
    Refused(ErrorCode, String),
}

struct Ctx {
    addr: ServerAddress,
    auth: AuthToken,
    nickname: String,
    out_rx: mpsc::UnboundedReceiver<ClientMsg>,
    telemetry: watch::Receiver<Option<Telemetry>>,
    ev_tx: mpsc::UnboundedSender<ConnEvent>,
    clock: Arc<Mutex<ClockEstimator>>,
    epoch: Instant,
    session: Option<String>,
    session_token: SessionToken,
    nickname_taken_since: Option<Instant>,
}

impl Ctx {
    fn local_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    async fn run(mut self) {
        let mut attempt: u32 = 0;
        loop {
            // Requests made while offline are stale; drop them.
            loop {
                match self.out_rx.try_recv() {
                    Ok(_) => continue,
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(mpsc::error::TryRecvError::Disconnected) => return,
                }
            }
            let (reason, refused) = match self.connect_once().await {
                Outcome::UserQuit | Outcome::Final => return,
                Outcome::RetryNow => continue,
                Outcome::Dropped(reason) => {
                    attempt = 0;
                    if self.ev_tx.send(ConnEvent::Disconnected { reason: reason.clone() }).is_err()
                    {
                        return;
                    }
                    (reason, None)
                }
                Outcome::Failed(reason) => (reason, None),
                Outcome::Refused(code, reason) => (reason, Some(code)),
            };
            attempt += 1;
            if self.ev_tx.send(ConnEvent::Reconnecting { attempt, reason, refused }).is_err() {
                return;
            }
            let delay = BACKOFF_MS[(attempt as usize - 1).min(BACKOFF_MS.len() - 1)];
            let wake = tokio::time::sleep(Duration::from_millis(delay));
            tokio::pin!(wake);
            loop {
                tokio::select! {
                    _ = &mut wake => break,
                    msg = self.out_rx.recv() => if msg.is_none() { return },
                }
            }
        }
    }

    fn hello(&self) -> ClientMsg {
        let auth = match (&self.session, &self.auth) {
            (Some(s), _) => Auth::Resume { session_token: s.clone() },
            (None, AuthToken::Host(t)) => Auth::Host { token: t.clone() },
            (None, AuthToken::Invite(t)) => Auth::Invite { token: t.clone() },
        };
        ClientMsg::Hello { protocol: PROTOCOL_VERSION, auth, nickname: self.nickname.clone() }
    }

    async fn connect_once(&mut self) -> Outcome {
        // A pinned link checks the server's certificate against the pin, not against
        // certificate authorities.
        let connector = self.addr.pin.as_deref().map(|pin| {
            tokio_tungstenite::Connector::Rustls(std::sync::Arc::new(crate::tls::pinned_config(
                pin,
            )))
        });
        let ws = match tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            tokio_tungstenite::connect_async_tls_with_config(
                self.addr.ws_url(),
                None,
                true,
                connector,
            ),
        )
        .await
        {
            Ok(Ok((ws, _))) => ws,
            Ok(Err(e)) => return Outcome::Failed(e.to_string()),
            Err(_) => return Outcome::Failed("connection timed out".into()),
        };
        let (mut sink, mut stream) = ws.split();
        if sink.send(Message::text(encode(&self.hello()))).await.is_err() {
            return Outcome::Failed("cannot send hello".into());
        }
        let first = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            loop {
                match stream.next().await {
                    Some(Ok(Message::Text(t))) => return decode_server(t.as_str()).ok(),
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return None,
                    Some(Ok(_)) => continue,
                }
            }
        })
        .await
        .ok()
        .flatten();
        match first {
            Some(ServerMsg::Welcome(w)) => {
                self.nickname_taken_since = None;
                let resumed = self.session.replace(w.session_token.clone()).is_some();
                self.session_token.set(Some(w.session_token.clone()));
                // From before this connection: whoever is told of it tells anew.
                self.telemetry.mark_unchanged();
                *self.clock.lock().expect("clock") = ClockEstimator::new();
                if self.ev_tx.send(ConnEvent::Connected { welcome: w, resumed }).is_err() {
                    return Outcome::UserQuit;
                }
            }
            Some(ServerMsg::Reject { code: ErrorCode::SessionExpired, .. })
                if self.session.is_some() =>
            {
                self.session = None;
                return Outcome::RetryNow;
            }
            Some(ServerMsg::Reject { code: ErrorCode::NicknameTaken, message }) => {
                // Usually our own previous session (app restarted, crash): it frees the
                // nickname when its resume grace expires, so keep trying for a while.
                let since = *self.nickname_taken_since.get_or_insert_with(Instant::now);
                if since.elapsed() < NICKNAME_RETRY {
                    return Outcome::Refused(ErrorCode::NicknameTaken, message);
                }
                let _ = self
                    .ev_tx
                    .send(ConnEvent::Rejected { code: ErrorCode::NicknameTaken, message });
                return Outcome::Final;
            }
            Some(ServerMsg::Reject { code: ErrorCode::TooManyRequests, message }) => {
                return Outcome::Refused(ErrorCode::TooManyRequests, message);
            }
            Some(ServerMsg::Reject { code, message }) => {
                let _ = self.ev_tx.send(ConnEvent::Rejected { code, message });
                return Outcome::Final;
            }
            _ => return Outcome::Failed("handshake failed".into()),
        }

        let mut pings_sent = 0u32;
        let mut next_ping = Instant::now();
        let mut last_pong = Instant::now();
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(next_ping) => {
                    if last_pong.elapsed() > PONG_TIMEOUT {
                        return Outcome::Dropped("server not responding".into());
                    }
                    let ping = ClientMsg::Ping {
                        client_time_ms: self.local_ms(),
                        telemetry: untold(&mut self.telemetry),
                    };
                    if sink.send(Message::text(encode(&ping))).await.is_err() {
                        return Outcome::Dropped("connection lost".into());
                    }
                    pings_sent += 1;
                    next_ping += if pings_sent < PING_BURST { PING_BURST_INTERVAL } else { PING_INTERVAL };
                }
                out = self.out_rx.recv() => match out {
                    Some(msg) => {
                        if sink.send(Message::text(encode(&msg))).await.is_err() {
                            return Outcome::Dropped("connection lost".into());
                        }
                    }
                    None => {
                        let _ = sink.send(Message::text(encode(&ClientMsg::Bye))).await;
                        let _ = sink.close().await;
                        return Outcome::UserQuit;
                    }
                },
                frame = stream.next() => match frame {
                    Some(Ok(Message::Text(t))) => match decode_server(t.as_str()) {
                        Ok(ServerMsg::Pong { client_time_ms, server_time_ms }) => {
                            last_pong = Instant::now();
                            let now = self.local_ms();
                            self.clock.lock().expect("clock").add_sample(client_time_ms, server_time_ms, now);
                        }
                        Ok(msg @ ServerMsg::Closing { reason }) => {
                            let _ = self.ev_tx.send(ConnEvent::Message(msg));
                            return if reason == CloseReason::Kicked {
                                Outcome::Final
                            } else {
                                Outcome::Dropped(format!("server closed the connection: {reason:?}"))
                            };
                        }
                        Ok(msg) => {
                            if self.ev_tx.send(ConnEvent::Message(msg)).is_err() {
                                return Outcome::UserQuit;
                            }
                        }
                        Err(e) => tracing::warn!("ignoring undecodable server message: {e}"),
                    },
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        return Outcome::Dropped("connection lost".into());
                    }
                    Some(Ok(_)) => {}
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use sppy_proto::{Delivery, RunId};

    use super::*;

    #[test]
    fn a_ping_tells_the_last_value_and_only_once() {
        let (tx, mut rx) = watch::channel(None);
        let drift = |ms| {
            Some(Telemetry {
                run: RunId(1),
                delivery: Delivery::Stream,
                download_failed: false,
                drift_ms: Some(ms),
            })
        };
        assert_eq!(untold(&mut rx), None);
        tx.send_replace(drift(1));
        tx.send_replace(drift(2));
        assert_eq!(untold(&mut rx), drift(2));
        assert_eq!(untold(&mut rx), None, "told already");
        tx.send_replace(drift(3));
        tx.send_replace(None);
        assert_eq!(untold(&mut rx), None, "taken back before a ping told it");
    }
}

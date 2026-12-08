//! One WebSocket connection: handshake, then pump messages between the socket and the hub.

use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use sppy_proto::{
    ClientMsg, CloseReason, ErrorCode, PROTOCOL_VERSION, ServerMsg, decode_client, encode,
};
use tokio::sync::{OwnedSemaphorePermit, oneshot};
use tokio::time::Instant;

use super::AppState;
use crate::hub::HubInput;
use crate::rate::TokenBucket;

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Largest accepted client message (a big PlaylistAdd fits comfortably).
const MAX_MESSAGE_BYTES: usize = 1 << 20;
/// Connections that have not joined yet: each may hold its slot for [`HELLO_TIMEOUT`].
pub const MAX_PENDING_CONNECTIONS: usize = 32;
/// ...and from one address at most this many: one address cannot keep everyone out.
pub const MAX_PENDING_PER_IP: usize = 4;

/// A connection waiting to join, counted for its address until it joins or goes.
pub struct PendingFrom {
    counts: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<std::net::IpAddr, usize>>>,
    ip: std::net::IpAddr,
}

impl PendingFrom {
    fn admit(state: &AppState, ip: std::net::IpAddr) -> Option<PendingFrom> {
        let ip = crate::tls::address_group(ip);
        let mut counts = state.pending_per_ip.lock().expect("pending counts");
        let n = counts.entry(ip).or_default();
        if *n >= MAX_PENDING_PER_IP {
            return None;
        }
        *n += 1;
        Some(PendingFrom { counts: state.pending_per_ip.clone(), ip })
    }
}

impl Drop for PendingFrom {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().expect("pending counts");
        if let Some(n) = counts.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                counts.remove(&self.ip);
            }
        }
    }
}
/// Messages a connection may send at once; after that one per [`MESSAGE_REFILL_MS`].
/// Far above what the app sends, even while someone holds a seek key.
pub const MAX_MESSAGE_BURST: u32 = 200;
const MESSAGE_REFILL_MS: u64 = 20;

pub async fn upgrade(
    ws: WebSocketUpgrade,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    State(state): State<AppState>,
) -> Response {
    let Some(from) = PendingFrom::admit(&state, peer.ip()) else {
        tracing::debug!("too many connections from {} waiting to join; refusing one", peer.ip());
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        tracing::warn!("too many connections waiting to join; refusing one");
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let pending = (permit, from);
    // Client messages are small; refuse anything big before it is buffered.
    ws.max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| connection(socket, state, pending))
}

async fn send(sink: &mut SplitSink<WebSocket, Message>, msg: &ServerMsg) -> bool {
    sink.send(Message::Text(encode(msg).into())).await.is_ok()
}

/// A peer that does not read for this long is gone, even if its pings still arrive:
/// otherwise this task waits forever and the messages for it pile up.
async fn send_within(
    sink: &mut SplitSink<WebSocket, Message>,
    msg: &ServerMsg,
    limit: Duration,
) -> bool {
    tokio::time::timeout(limit, send(sink, msg)).await.unwrap_or(false)
}

async fn close_with(sink: &mut SplitSink<WebSocket, Message>, msg: ServerMsg) {
    let _ = send(sink, &msg).await;
    let _ = sink.send(Message::Close(None)).await;
}

async fn connection(
    socket: WebSocket,
    state: AppState,
    pending: (OwnedSemaphorePermit, PendingFrom),
) {
    let (mut sink, mut stream) = socket.split();

    let hello = match tokio::time::timeout(HELLO_TIMEOUT, stream.next()).await {
        Ok(Some(Ok(Message::Text(t)))) => decode_client(t.as_str()).ok(),
        _ => None,
    };
    let Some(ClientMsg::Hello { protocol, auth, nickname, .. }) = hello else {
        close_with(&mut sink, ServerMsg::Closing { reason: CloseReason::ProtocolError }).await;
        return;
    };
    if protocol != PROTOCOL_VERSION {
        let reject = ServerMsg::Reject {
            code: ErrorCode::VersionMismatch { server_protocol: PROTOCOL_VERSION },
            message: format!("server protocol v{PROTOCOL_VERSION}, client v{protocol}"),
        };
        close_with(&mut sink, reject).await;
        return;
    }

    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (out_tx, mut out_rx) = crate::outbound::channel();
    let (reply_tx, reply_rx) = oneshot::channel();
    let join = HubInput::Join { auth, nickname, conn_id, out: out_tx, reply: reply_tx };
    if state.hub.send(join).is_err() {
        close_with(&mut sink, ServerMsg::Closing { reason: CloseReason::ServerShutdown }).await;
        return;
    }
    let seat = match reply_rx.await {
        Ok(Ok(seat)) => {
            drop(pending);
            seat
        }
        Ok(Err(reject)) => {
            close_with(&mut sink, reject).await;
            return;
        }
        Err(_) => {
            close_with(&mut sink, ServerMsg::Closing { reason: CloseReason::ServerShutdown }).await;
            return;
        }
    };

    let ping_timeout = Duration::from_millis(state.ping_timeout_ms);
    let mut deadline = Instant::now() + ping_timeout;
    let started = Instant::now();
    let mut rate = TokenBucket::new(0, MAX_MESSAGE_BURST, MESSAGE_REFILL_MS);
    let mut said_bye = false;
    loop {
        tokio::select! {
            out = out_rx.recv() => match out {
                Some(msg) => {
                    let closing = msg.is_closing();
                    let sent = sink.send(Message::Text(msg.text().clone()));
                    if !tokio::time::timeout(ping_timeout, sent).await.is_ok_and(|r| r.is_ok()) {
                        tracing::info!(room = seat.room, participant = seat.pid.0, "not reading; disconnecting");
                        break;
                    }
                    if closing {
                        let _ = sink.send(Message::Close(None)).await;
                        break;
                    }
                }
                None => break,
            },
            frame = stream.next() => {
                let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                if frame.is_some() && !rate.try_take(elapsed) {
                    tracing::warn!(room = seat.room, participant = seat.pid.0, "too many messages; disconnecting");
                    close_with(&mut sink, ServerMsg::Closing { reason: CloseReason::ProtocolError }).await;
                    break;
                }
                match frame {
                Some(Ok(Message::Text(t))) => match decode_client(t.as_str()) {
                    Ok(ClientMsg::Ping { client_time_ms }) => {
                        deadline = Instant::now() + ping_timeout;
                        let pong = ServerMsg::Pong { client_time_ms, server_time_ms: state.clock.now_ms() };
                        if !send_within(&mut sink, &pong, ping_timeout).await {
                            break;
                        }
                    }
                    Ok(ClientMsg::Bye) => {
                        said_bye = true;
                        let _ = state.hub.send(HubInput::Bye { seat });
                        break;
                    }
                    Ok(ClientMsg::Hello { .. }) | Err(_) => {
                        // What was wrong, not the text itself: it may hold anything.
                        let what = match decode_client(t.as_str()) {
                            Ok(_) => "a second Hello".to_owned(),
                            Err(e) => format!("{:?} error in a {}-byte message", e.classify(), t.len()),
                        };
                        tracing::warn!(room = seat.room, participant = seat.pid.0, "unreadable message ({what}); disconnecting");
                        let _ = state.hub.send(HubInput::ProtocolError { seat });
                        close_with(&mut sink, ServerMsg::Closing { reason: CloseReason::ProtocolError }).await;
                        break;
                    }
                    Ok(msg) => {
                        let _ = state.hub.send(HubInput::Msg { seat, msg });
                    }
                },
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
                }
            },
            _ = tokio::time::sleep_until(deadline) => {
                tracing::info!(room = seat.room, participant = seat.pid.0, "ping timeout");
                break;
            }
        }
    }
    if !said_bye {
        let _ = state.hub.send(HubInput::Disconnected { seat, conn_id });
    }
}

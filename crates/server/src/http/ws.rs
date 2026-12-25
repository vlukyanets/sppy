//! One WebSocket connection: handshake, then pump messages between the socket and the hub.

use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures_util::stream::SplitSink;
use futures_util::{Sink, SinkExt, StreamExt};
use sppy_proto::{
    ClientMsg, CloseReason, ErrorCode, PROTOCOL_VERSION, ServerMsg, decode_client, encode,
};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::AppState;
use crate::hub::HubInput;
use crate::places::Place;
use crate::rate::TokenBucket;

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Largest accepted client message (a big PlaylistAdd fits comfortably).
const MAX_MESSAGE_BYTES: usize = 1 << 20;
/// Messages a connection may send at once; after that one per [`MESSAGE_REFILL_MS`].
/// Far above what the app sends, even while someone holds a seek key.
pub const MAX_MESSAGE_BURST: u32 = 200;
const MESSAGE_REFILL_MS: u64 = 20;

pub async fn upgrade(
    ws: WebSocketUpgrade,
    place: Option<Extension<Place>>,
    State(state): State<AppState>,
) -> Response {
    let Some(Extension(place)) = place else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    // Client messages are small; refuse anything big before it is buffered.
    ws.max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| connection(socket, state, place))
}

async fn send(sink: &mut (impl Sink<Message> + Unpin), msg: &ServerMsg) -> bool {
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

/// Say goodbye and close, for as long as [`send_within`] waits for a peer that does not read.
async fn close_with(sink: &mut (impl Sink<Message> + Unpin), msg: ServerMsg, limit: Duration) {
    let goodbye = async {
        let _ = send(sink, &msg).await;
        let _ = sink.send(Message::Close(None)).await;
    };
    let _ = tokio::time::timeout(limit, goodbye).await;
}

async fn connection(socket: WebSocket, state: AppState, place: Place) {
    let (mut sink, mut stream) = socket.split();
    let ping_timeout = Duration::from_millis(state.ping_timeout_ms);

    // Until it joins, a connection may have to make way for a newer one (see `Places`).
    let hello = tokio::select! {
        hello = tokio::time::timeout(HELLO_TIMEOUT, stream.next()) => match hello {
            Ok(Some(Ok(Message::Text(t)))) => decode_client(t.as_str()).ok(),
            _ => None,
        },
        () = place.evicted() => return,
    };
    let Some(ClientMsg::Hello { protocol, auth, nickname, .. }) = hello else {
        close_with(
            &mut sink,
            ServerMsg::Closing { reason: CloseReason::ProtocolError },
            ping_timeout,
        )
        .await;
        return;
    };
    if protocol != PROTOCOL_VERSION {
        let reject = ServerMsg::Reject {
            code: ErrorCode::VersionMismatch { server_protocol: PROTOCOL_VERSION },
            message: format!("server protocol v{PROTOCOL_VERSION}, client v{protocol}"),
        };
        close_with(&mut sink, reject, ping_timeout).await;
        return;
    }

    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (out_tx, mut out_rx) = crate::outbound::channel();
    let (reply_tx, reply_rx) = oneshot::channel();
    let join = HubInput::Join { auth, nickname, conn_id, out: out_tx, reply: reply_tx };
    if state.hub.send(join).is_err() {
        close_with(
            &mut sink,
            ServerMsg::Closing { reason: CloseReason::ServerShutdown },
            ping_timeout,
        )
        .await;
        return;
    }
    let seat = match reply_rx.await {
        Ok(Ok(seat)) => {
            place.promote();
            seat
        }
        Ok(Err(reject)) => {
            close_with(&mut sink, reject, ping_timeout).await;
            return;
        }
        Err(_) => {
            close_with(
                &mut sink,
                ServerMsg::Closing { reason: CloseReason::ServerShutdown },
                ping_timeout,
            )
            .await;
            return;
        }
    };

    let mut deadline = Instant::now() + ping_timeout;
    let started = Instant::now();
    let mut rate = TokenBucket::new(0, MAX_MESSAGE_BURST, MESSAGE_REFILL_MS);
    let mut said_bye = false;
    let mut spoke = false;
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
                        let close = sink.send(Message::Close(None));
                        let _ = tokio::time::timeout(ping_timeout, close).await;
                        break;
                    }
                }
                None => break,
            },
            frame = stream.next() => {
                let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                if frame.is_some() && !rate.try_take(elapsed) {
                    tracing::warn!(room = seat.room, participant = seat.pid.0, "too many messages; disconnecting");
                    close_with(&mut sink, ServerMsg::Closing { reason: CloseReason::ProtocolError }, ping_timeout).await;
                    break;
                }
                if !spoke && matches!(frame, Some(Ok(Message::Text(_)))) {
                    spoke = true;
                    let _ = state.hub.send(HubInput::Spoke { seat });
                }
                match frame {
                Some(Ok(Message::Text(t))) => match decode_client(t.as_str()) {
                    Ok(ClientMsg::Ping { client_time_ms, telemetry }) => {
                        deadline = Instant::now() + ping_timeout;
                        let pong = ServerMsg::Pong { client_time_ms, server_time_ms: state.clock.now_ms() };
                        if !send_within(&mut sink, &pong, ping_timeout).await {
                            break;
                        }
                        // After the answer: the client measures the clock by it.
                        if telemetry.is_some() {
                            let msg = ClientMsg::Ping { client_time_ms, telemetry };
                            let _ = state.hub.send(HubInput::Msg { seat, msg });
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
                        close_with(&mut sink, ServerMsg::Closing { reason: CloseReason::ProtocolError }, ping_timeout).await;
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
            // Its address had all the members' places it may, so it stayed a newcomer
            // (see `Places`): it makes way like one, rather than stay open counted nowhere.
            () = place.evicted() => {
                tracing::info!(room = seat.room, participant = seat.pid.0, "made way for a newer connection");
                break;
            }
        }
    }
    if !said_bye {
        let _ = state.hub.send(HubInput::Disconnected { seat });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A peer that has stopped reading takes no goodbye either: the connection ends anyway.
    #[tokio::test]
    async fn a_goodbye_nobody_reads_is_given_up() {
        let mut stuck = Box::pin(futures_util::sink::unfold((), |(), _: Message| {
            std::future::pending::<Result<(), axum::Error>>()
        }));
        let bye = ServerMsg::Closing { reason: CloseReason::ProtocolError };
        let closed = close_with(&mut stuck, bye, Duration::from_millis(10));
        let ended = tokio::time::timeout(Duration::from_secs(5), closed).await;
        assert!(ended.is_ok(), "still waiting");
    }
}

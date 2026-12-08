//! The queue of messages from the hub to one connection. A message is encoded once, also
//! when it goes to everyone: the copies share one buffer. The queue is bounded in messages
//! and in bytes, so a participant who does not read is let go before the server keeps
//! megabytes for it (a playlist goes whole to everyone with each change).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::ws::Utf8Bytes;
use sppy_proto::{ServerMsg, encode};
use tokio::sync::mpsc;

/// Messages waiting for one participant.
pub const MAX_MESSAGES: usize = 256;
/// Bytes waiting for one participant: a dozen of the largest playlists.
pub const MAX_BYTES: usize = 16 << 20;

/// A message, encoded.
#[derive(Debug, Clone)]
pub struct Encoded {
    text: Utf8Bytes,
    closing: bool,
}

impl Encoded {
    pub fn new(msg: &ServerMsg) -> Encoded {
        Encoded { text: encode(msg).into(), closing: matches!(msg, ServerMsg::Closing { .. }) }
    }

    pub fn text(&self) -> &Utf8Bytes {
        &self.text
    }

    /// The connection ends after this one.
    pub fn is_closing(&self) -> bool {
        self.closing
    }
}

/// The receiver is too far behind: let it go.
#[derive(Debug, PartialEq, Eq)]
pub struct Overflow;

/// The hub's end.
#[derive(Debug, Clone)]
pub struct Outbound {
    tx: mpsc::Sender<Encoded>,
    queued: Arc<AtomicUsize>,
    max_bytes: usize,
}

/// The connection's end.
#[derive(Debug)]
pub struct Inbound {
    rx: mpsc::Receiver<Encoded>,
    queued: Arc<AtomicUsize>,
}

pub fn channel() -> (Outbound, Inbound) {
    with_limits(MAX_MESSAGES, MAX_BYTES)
}

pub fn with_limits(max_messages: usize, max_bytes: usize) -> (Outbound, Inbound) {
    let (tx, rx) = mpsc::channel(max_messages);
    let queued = Arc::new(AtomicUsize::new(0));
    (Outbound { tx, queued: queued.clone(), max_bytes }, Inbound { rx, queued })
}

impl Outbound {
    /// Queue `msg`; a connection already gone takes it silently. One message larger than
    /// the byte limit still goes into an empty queue.
    pub fn try_send(&self, msg: Encoded) -> Result<(), Overflow> {
        let len = msg.text.len();
        let before = self.queued.fetch_add(len, Ordering::SeqCst);
        if before > 0 && before + len > self.max_bytes {
            self.queued.fetch_sub(len, Ordering::SeqCst);
            return Err(Overflow);
        }
        match self.tx.try_send(msg) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.queued.fetch_sub(len, Ordering::SeqCst);
                match e {
                    mpsc::error::TrySendError::Full(_) => Err(Overflow),
                    mpsc::error::TrySendError::Closed(_) => Ok(()),
                }
            }
        }
    }

    pub fn try_send_msg(&self, msg: &ServerMsg) -> Result<(), Overflow> {
        self.try_send(Encoded::new(msg))
    }
}

impl Inbound {
    pub async fn recv(&mut self) -> Option<Encoded> {
        let msg = self.rx.recv().await?;
        self.queued.fetch_sub(msg.text.len(), Ordering::SeqCst);
        Some(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(len: usize) -> Encoded {
        Encoded::new(&ServerMsg::InviteToken { token: "x".repeat(len) })
    }

    #[tokio::test]
    async fn the_queue_is_bounded_in_bytes() {
        let (out, mut inbound) = with_limits(100, 1000);
        assert_eq!(out.try_send(chat(400)), Ok(()));
        assert_eq!(out.try_send(chat(400)), Ok(()));
        assert_eq!(out.try_send(chat(400)), Err(Overflow), "over 1000 bytes waiting");
        inbound.recv().await.unwrap();
        assert_eq!(out.try_send(chat(400)), Ok(()), "room again once one was read");
    }

    #[tokio::test]
    async fn one_large_message_still_goes_into_an_empty_queue() {
        let (out, mut inbound) = with_limits(100, 1000);
        assert_eq!(out.try_send(chat(5000)), Ok(()));
        assert_eq!(out.try_send(chat(10)), Err(Overflow));
        inbound.recv().await.unwrap();
        assert_eq!(out.try_send(chat(10)), Ok(()));
    }

    #[tokio::test]
    async fn the_queue_is_bounded_in_messages() {
        let (out, _inbound) = with_limits(2, 1000);
        assert_eq!(out.try_send(chat(1)), Ok(()));
        assert_eq!(out.try_send(chat(1)), Ok(()));
        assert_eq!(out.try_send(chat(1)), Err(Overflow));
    }

    #[tokio::test]
    async fn a_closed_connection_takes_messages_silently() {
        let (out, inbound) = with_limits(2, 1000);
        drop(inbound);
        assert_eq!(out.try_send(chat(1)), Ok(()));
        assert_eq!(out.queued.load(Ordering::SeqCst), 0);
    }
}

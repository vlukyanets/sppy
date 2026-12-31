//! The queue of messages from the hub to one connection. A message is encoded once, also
//! when it goes to everyone: the copies share one buffer. The queue is bounded in messages
//! and in bytes, so a participant who does not read is let go before the server keeps
//! megabytes for it. A playlist goes whole to everyone with each change: only the newest one
//! waits, or whoever changes a large one again and again could have everyone else let go.
//! So does the library, which is not counted: everyone's copy is the same buffer, and that
//! of a large collection alone takes more than all else may.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::ws::Utf8Bytes;
use sppy_proto::{ServerMsg, encode};
use tokio::sync::mpsc;

/// Messages waiting for one participant: more than a full room of guests can cause, at the
/// rates they are held to, before a connection that is gone is noticed.
pub const MAX_MESSAGES: usize = 4096;
/// Bytes waiting for one participant: a dozen of the largest playlists.
pub const MAX_BYTES: usize = 16 << 20;

/// A message, encoded.
#[derive(Debug, Clone)]
pub struct Encoded {
    text: Utf8Bytes,
    closing: bool,
    whole: Option<Whole>,
}

/// What is always sent as a whole, so that only the newest is of use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Whole {
    Playlist,
    Library,
}

impl Encoded {
    pub fn new(msg: &ServerMsg) -> Encoded {
        Encoded {
            text: encode(msg).into(),
            closing: matches!(msg, ServerMsg::Closing { .. }),
            whole: match msg {
                ServerMsg::Playlist { .. } => Some(Whole::Playlist),
                ServerMsg::Library { .. } => Some(Whole::Library),
                _ => None,
            },
        }
    }

    pub fn text(&self) -> &Utf8Bytes {
        &self.text
    }

    /// The bytes that count as waiting.
    fn counted(&self) -> usize {
        if self.whole == Some(Whole::Library) { 0 } else { self.text.len() }
    }

    /// The connection ends after this one.
    pub fn is_closing(&self) -> bool {
        self.closing
    }
}

/// The receiver is too far behind: let it go.
#[derive(Debug, PartialEq, Eq)]
pub struct Overflow;

#[derive(Debug)]
enum Waiting {
    Message(Encoded),
    /// The place in the queue of the one in [`Shared::newest`].
    Whole(Whole),
}

#[derive(Debug, Default)]
struct Shared {
    /// Bytes waiting.
    queued: AtomicUsize,
    /// The newest playlist and the newest library, while they wait.
    newest: Mutex<[Option<Encoded>; 2]>,
}

impl Shared {
    /// Make room for `len` more bytes.
    fn take(&self, len: usize, max_bytes: usize) -> Result<(), Overflow> {
        let before = self.queued.fetch_add(len, Ordering::SeqCst);
        if len > 0 && before > 0 && before + len > max_bytes {
            self.give_back(len);
            return Err(Overflow);
        }
        Ok(())
    }

    fn give_back(&self, len: usize) {
        self.queued.fetch_sub(len, Ordering::SeqCst);
    }

    fn take_newest(&self, whole: Whole) -> Option<Encoded> {
        let newest = self.newest.lock().expect("newest lock")[whole as usize].take()?;
        self.give_back(newest.counted());
        Some(newest)
    }
}

/// The hub's end.
#[derive(Debug, Clone)]
pub struct Outbound {
    tx: mpsc::Sender<Waiting>,
    shared: Arc<Shared>,
    max_bytes: usize,
}

/// The connection's end.
#[derive(Debug)]
pub struct Inbound {
    rx: mpsc::Receiver<Waiting>,
    shared: Arc<Shared>,
}

pub fn channel() -> (Outbound, Inbound) {
    with_limits(MAX_MESSAGES, MAX_BYTES)
}

pub fn with_limits(max_messages: usize, max_bytes: usize) -> (Outbound, Inbound) {
    let (tx, rx) = mpsc::channel(max_messages);
    let shared = Arc::new(Shared::default());
    (Outbound { tx, shared: shared.clone(), max_bytes }, Inbound { rx, shared })
}

impl Outbound {
    /// Queue `msg`; a connection already gone takes it silently. One message larger than
    /// the byte limit still goes into an empty queue. A playlist or a library takes the place
    /// of the one still waiting, so it may come before messages older than it.
    pub fn try_send(&self, msg: Encoded) -> Result<(), Overflow> {
        let len = msg.counted();
        let Some(whole) = msg.whole else {
            self.shared.take(len, self.max_bytes)?;
            return self.queue(Waiting::Message(msg), len).map(drop);
        };
        let mut newest = self.shared.newest.lock().expect("newest lock");
        let waiting = &mut newest[whole as usize];
        let before = waiting.take();
        if let Some(before) = &before {
            self.shared.give_back(before.counted());
        }
        self.shared.take(len, self.max_bytes)?;
        if before.is_some() || self.queue(Waiting::Whole(whole), len)? {
            *waiting = Some(msg);
        }
        Ok(())
    }

    /// Whether it waits now, its `len` bytes taken already; not if the connection is gone.
    fn queue(&self, waiting: Waiting, len: usize) -> Result<bool, Overflow> {
        let Err(e) = self.tx.try_send(waiting) else { return Ok(true) };
        self.shared.give_back(len);
        match e {
            mpsc::error::TrySendError::Full(_) => Err(Overflow),
            mpsc::error::TrySendError::Closed(_) => Ok(false),
        }
    }

    pub fn try_send_msg(&self, msg: &ServerMsg) -> Result<(), Overflow> {
        self.try_send(Encoded::new(msg))
    }
}

impl Inbound {
    pub async fn recv(&mut self) -> Option<Encoded> {
        loop {
            match self.rx.recv().await? {
                Waiting::Message(msg) => {
                    self.shared.give_back(msg.counted());
                    return Some(msg);
                }
                Waiting::Whole(whole) => {
                    if let Some(newest) = self.shared.take_newest(whole) {
                        return Some(newest);
                    }
                }
            }
        }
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

    /// Whoever reads slowly gets the playlist as it is now, not each of its versions: a guest
    /// who keeps changing a large one could have everyone let go otherwise.
    #[tokio::test]
    async fn a_new_playlist_takes_the_place_of_one_still_waiting() {
        let playlist = |title: &str| ServerMsg::Playlist {
            items: vec![sppy_proto::Item {
                item_id: sppy_proto::ItemId(1),
                source: sppy_proto::Source::Url { url: "https://example.org/v".into() },
                title: title.repeat(600),
                duration_ms: None,
                fingerprint: None,
                subtitles: Vec::new(),
                added_by: sppy_proto::ParticipantId(1),
                watched: false,
            }],
        };
        // Six places: one for the playlist, however often it changes.
        let (out, mut inbound) = with_limits(6, 2000);
        for (n, title) in ["a", "b", "c", "d", "e"].into_iter().enumerate() {
            assert_eq!(out.try_send_msg(&playlist(title)), Ok(()), "{title}");
            assert_eq!(out.try_send(chat(n)), Ok(()));
        }
        // Before what was said since: that may name an item it adds.
        let last = Encoded::new(&playlist("e"));
        assert_eq!(inbound.recv().await.unwrap().text(), last.text());
        for n in 0..5 {
            assert_eq!(inbound.recv().await.unwrap().text(), chat(n).text());
        }
        // One that was read is not taken back.
        assert_eq!(out.try_send_msg(&playlist("f")), Ok(()));
        assert_eq!(inbound.recv().await.unwrap().text(), Encoded::new(&playlist("f")).text());
    }

    /// The library of a large collection is larger than all else that may wait: it must not
    /// have those let go who are just being sent it.
    #[tokio::test]
    async fn a_library_leaves_the_room_there_is_to_the_others() {
        let library = |name: &str| {
            let name = name.repeat(5000);
            let roots = vec![sppy_proto::LibraryNode::Dir { name, children: vec![] }];
            Encoded::new(&ServerMsg::Library { roots })
        };
        let (out, mut inbound) = with_limits(3, 1000);
        assert_eq!(out.try_send(chat(400)), Ok(()));
        for name in ["a", "b", "c"] {
            assert_eq!(out.try_send(library(name)), Ok(()), "{name}");
        }
        assert_eq!(out.try_send(chat(300)), Ok(()));
        assert_eq!(out.try_send(chat(400)), Err(Overflow), "the others are still counted");
        assert_eq!(inbound.recv().await.unwrap().text(), chat(400).text());
        assert_eq!(inbound.recv().await.unwrap().text(), library("c").text(), "only the newest");
        assert_eq!(inbound.recv().await.unwrap().text(), chat(300).text());
        assert_eq!(out.try_send(chat(900)), Ok(()), "nothing is counted any longer");
    }

    #[tokio::test]
    async fn a_closed_connection_takes_messages_silently() {
        let (out, inbound) = with_limits(2, 1000);
        drop(inbound);
        for _ in 0..5 {
            assert_eq!(out.try_send(chat(400)), Ok(()));
        }
    }
}

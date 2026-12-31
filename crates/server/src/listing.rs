//! The library as the clients get it: the room only tells them which one there is, and they
//! fetch it (`GET /library`) beside the room's messages. For a large collection it is
//! megabytes, which on a slow link would hold up play, pause and the pings.

use std::sync::Arc;

use axum::body::Bytes;
use sppy_proto::{LibraryList, LibraryNode, MAX_LIBRARY_BYTES};
use tokio::sync::OnceCell;

#[derive(Debug)]
pub struct Listing {
    /// Made of what is in it: the same library has the same version after a restart too.
    pub version: String,
    /// `None`: larger than any client takes ([`MAX_LIBRARY_BYTES`]).
    json: Option<Bytes>,
    packed: Arc<OnceCell<Bytes>>,
}

impl Listing {
    pub fn new(roots: Vec<LibraryNode>) -> Listing {
        Self::with_limit(roots, MAX_LIBRARY_BYTES)
    }

    fn with_limit(roots: Vec<LibraryNode>, max_bytes: usize) -> Listing {
        let mut list = LibraryList { version: String::new(), roots };
        let hash = blake3::hash(sppy_proto::encode(&list).as_bytes());
        list.version = hash.to_hex()[..32].to_owned();
        let json = sppy_proto::encode(&list);
        let fits = json.len() <= max_bytes;
        if !fits {
            tracing::error!(
                "the shared folders hold too many files to show: the list takes {} MiB, at \
                 most {} MiB are possible. Share fewer folders.",
                json.len() >> 20,
                max_bytes >> 20
            );
        }
        let json = fits.then(|| json.into());
        Listing { version: list.version, json, packed: Default::default() }
    }

    /// The JSON of a [`LibraryList`], deflated: made for the first who asks, away from the
    /// rooms, and kept even if they leave before it is done. `None` if it is too large.
    pub async fn packed(&self) -> Option<Bytes> {
        if let Some(packed) = self.packed.get() {
            return Some(packed.clone());
        }
        let (cell, json) = (self.packed.clone(), self.json.clone()?);
        // The higher levels make it no smaller: most of it is hashes.
        let work = move || miniz_oxide::deflate::compress_to_vec_zlib(&json, 1);
        let pack = async || {
            tokio::task::spawn_blocking(work).await.expect("packing does not panic").into()
        };
        let packing = tokio::spawn(async move { cell.get_or_init(pack).await.clone() });
        Some(packing.await.expect("packing does not panic"))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::FutureExt;

    use super::*;

    fn dir(name: &str) -> Vec<LibraryNode> {
        vec![LibraryNode::Dir { name: name.into(), children: vec![] }]
    }

    #[tokio::test]
    async fn a_client_reads_what_was_packed() {
        let listing = Listing::new(dir(&"Films".repeat(1000)));
        let packed = listing.packed().await.unwrap();
        assert!(packed.len() < 500, "{} bytes", packed.len());
        let json = miniz_oxide::inflate::decompress_to_vec_zlib(&packed).unwrap();
        let list: LibraryList = serde_json::from_slice(&json).unwrap();
        assert_eq!(list.roots, dir(&"Films".repeat(1000)));
        assert_eq!(list.version, listing.version);
    }

    /// Whoever asks and leaves at once must not have it packed anew each time.
    #[tokio::test]
    async fn what_was_packed_for_one_who_left_is_kept() {
        let listing = Listing::new(dir("Films"));
        assert!(listing.packed().now_or_never().is_none(), "packed at once");
        let kept = async {
            while listing.packed.get().is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), kept).await.expect("thrown away");
    }

    #[test]
    fn the_version_follows_what_is_in_it() {
        let version = |name| Listing::new(dir(name)).version;
        assert_eq!(version("Films"), version("Films"));
        assert_ne!(version("Films"), version("Series"));
    }

    /// Not an empty one instead: the clients would say that nothing is shared.
    #[tokio::test]
    async fn a_library_no_client_would_take_is_not_sent() {
        let listing = |max| Listing::with_limit(dir(&"x".repeat(1000)), max);
        assert!(listing(2000).packed().await.is_some());
        assert!(listing(1000).packed().await.is_none());
        assert_ne!(listing(1000).version, Listing::new(Vec::new()).version);
    }
}

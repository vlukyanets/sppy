//! Fetches the server's library beside the room's connection: it can be megabytes, and on a
//! slow link neither the room's messages nor the pings may wait for it.

use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header;
use sppy_proto::{LibraryList, MAX_LIBRARY_BYTES};

use crate::relay::Upstream;

/// The longest the server may send nothing.
const SILENCE: Duration = Duration::from_secs(30);
/// Before the next attempt; the last one again and again.
const PAUSES: [Duration; 3] =
    [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(5)];

/// The library, however many attempts it takes. `None`: the server sends something else.
pub async fn fetch(server: Upstream) -> Option<LibraryList> {
    let mut pauses = PAUSES.into_iter();
    let mut failed = 0;
    let packed = loop {
        match attempt(&server).await {
            Ok(packed) => break packed?,
            Err(e) => {
                tracing::debug!("the library did not come: {e}");
                failed += 1;
                // Once: it goes on for as long as the server is there.
                if failed == PAUSES.len() {
                    tracing::warn!("the library still does not come, trying on: {e}");
                }
            }
        }
        tokio::time::sleep(pauses.next().unwrap_or(PAUSES[PAUSES.len() - 1])).await;
    };
    // Tens of megabytes: not on a thread that others wait for.
    tokio::task::spawn_blocking(move || unpack(&packed)).await.ok()?
}

/// `None`: more than any library takes.
async fn attempt(server: &Upstream) -> Result<Option<Vec<u8>>, String> {
    let request = server.get("/library").header(header::ACCEPT_ENCODING, "deflate").send();
    let silent = |_| "the server says nothing".to_owned();
    let answer = tokio::time::timeout(SILENCE, request).await.map_err(silent)?;
    let answer = answer.and_then(|a| a.error_for_status()).map_err(|e| e.to_string())?;
    let mut body = answer.bytes_stream();
    let mut packed = Vec::new();
    while let Some(chunk) = tokio::time::timeout(SILENCE, body.next()).await.map_err(silent)? {
        packed.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
        if packed.len() > MAX_LIBRARY_BYTES {
            return Ok(None);
        }
    }
    Ok(Some(packed))
}

fn unpack(packed: &[u8]) -> Option<LibraryList> {
    let json =
        miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(packed, MAX_LIBRARY_BYTES).ok();
    let list = json.and_then(|json| serde_json::from_slice(&json).ok());
    if list.is_none() {
        tracing::warn!("the server's library cannot be read ({} bytes)", packed.len());
    }
    list
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;

    use super::*;
    use crate::connection::SessionToken;

    /// A comeback between two attempts brings a new token, and the one before ends.
    #[tokio::test]
    async fn a_refused_attempt_is_followed_by_one_with_the_token_of_then() {
        let list = LibraryList { version: "1".into(), roots: vec![] };
        let packed =
            miniz_oxide::deflate::compress_to_vec_zlib(sppy_proto::encode(&list).as_bytes(), 1);
        let token = SessionToken::default();
        token.set(Some("old".into()));
        let comeback = token.clone();
        let answer = async move |headers: HeaderMap| {
            if headers[header::AUTHORIZATION] == "Bearer new" {
                return packed.into_response();
            }
            comeback.set(Some("new".into()));
            StatusCode::UNAUTHORIZED.into_response()
        };
        let app = axum::Router::new().route("/library", axum::routing::get(answer));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let relay = crate::relay::start(server, None, token).unwrap();
        let fetched = tokio::time::timeout(Duration::from_secs(20), fetch(relay.upstream.clone()));
        assert_eq!(fetched.await.expect("tried once only"), Some(list));
    }

    #[test]
    fn what_unpacks_to_more_than_a_library_is_refused() {
        let pack = |json: &[u8]| miniz_oxide::deflate::compress_to_vec_zlib(json, 1);
        let list = LibraryList { version: "1".into(), roots: vec![] };
        let json = sppy_proto::encode(&list);
        assert_eq!(unpack(&pack(json.as_bytes())), Some(list));
        // Blanks are fine in JSON: only the size is wrong.
        let bomb = json + &" ".repeat(MAX_LIBRARY_BYTES);
        assert_eq!(unpack(&pack(bomb.as_bytes())), None);
        assert_eq!(unpack(b"not packed"), None);
    }
}

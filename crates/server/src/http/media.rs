//! `GET /media/{file_id}` and `GET /media/{file_id}/sub/{index}` with Range support, and
//! `GET /library`.

use std::path::PathBuf;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use tokio::sync::OwnedSemaphorePermit;
use tower::ServiceExt;
use tower_http::services::ServeFile;

use super::AppState;
use super::serve::Holder;
use crate::disks::Disks;
use crate::library::SharedPlaces;
use crate::places::Place;

/// The session token of `Authorization: Bearer <token>`. Never taken from the URL: URLs
/// end up in players' titles and histories and in proxies' logs.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(token.trim())
}

/// Let a participant's request in: what counts it among their downloads, or the refusal.
fn admit(state: &AppState, req: &Request) -> Result<OwnedSemaphorePermit, StatusCode> {
    let session = bearer(req.headers())
        .and_then(|t| state.media.session(t))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if let Some(place) = req.extensions().get::<Place>() {
        place.promote();
    }
    if let Some(holder) = req.extensions().get::<Holder>() {
        holder.set(session.present);
    }
    session.downloads.try_acquire_owned().map_err(|_| StatusCode::TOO_MANY_REQUESTS)
}

/// How much of the library a connection takes at a time: whoever reads nothing has the server
/// keep a few of these for them, the rest is shared.
const LIBRARY_CHUNK: usize = 64 << 10;

pub async fn library(State(state): State<AppState>, req: Request) -> Response {
    let download = match admit(&state, &req) {
        Ok(download) => download,
        Err(refusal) => return refusal.into_response(),
    };
    let Some(listing) = state.media.listing() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(mut rest) = listing.packed().await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let headers = [
        (header::CONTENT_TYPE, "application/json".to_owned()),
        (header::CONTENT_ENCODING, "deflate".to_owned()),
        (header::CONTENT_LENGTH, rest.len().to_string()),
    ];
    let chunks = std::iter::from_fn(move || {
        // Counted until the last of it is sent, or given up.
        let _ = &download;
        let chunk = rest.split_to(rest.len().min(LIBRARY_CHUNK));
        (!chunk.is_empty()).then_some(Ok::<_, std::convert::Infallible>(chunk))
    });
    (headers, Body::from_stream(futures_util::stream::iter(chunks))).into_response()
}

async fn serve(
    state: &AppState,
    file_id: &str,
    sub: Option<u32>,
    companion: bool,
    req: Request,
) -> Response {
    let download = match admit(state, &req) {
        Ok(download) => download,
        Err(refusal) => return refusal.into_response(),
    };
    let Some((path, places)) = state.media.resolve(file_id, sub, companion) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let sent = send_file(&state.media.disks, path, places, req, OPEN_WAIT).await;
    sent.map(|body| {
        // Counted until the last of it is sent, or given up.
        let counted = body.into_data_stream().inspect(move |_| {
            let _ = &download;
        });
        Body::from_stream(counted)
    })
}

/// How long a file may take to open: a sleeping disk has long spun up by then. After that the
/// connection is let go, so that those to a drive that is gone do not pile up.
const OPEN_WAIT: Duration = Duration::from_secs(30);

/// The file at `path`, or the part of it `req` asks for.
async fn send_file(
    disks: &Disks,
    path: PathBuf,
    places: SharedPlaces,
    req: Request,
    wait: Duration,
) -> Response {
    let Some(root) = places.root_of(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let disk = match disks.of(root) {
        Ok(disk) => disk,
        Err(e) => {
            tracing::error!("cannot read {}: {e}", path.display());
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let file = path.clone();
    let open = async {
        if !disk.ask(move || places.may_open(&file)).await.unwrap_or(false) {
            tracing::warn!("{} is not a shared file any more, not sent", path.display());
            return StatusCode::NOT_FOUND.into_response();
        }
        match disk.run(ServeFile::new(&path).oneshot(req)).await {
            Ok(res) => res.map(|body| {
                Body::from_stream(disk.clone().stream(Body::new(body).into_data_stream()))
            }),
            Err(e) => match e {},
        }
    };
    tokio::time::timeout(wait, open).await.unwrap_or_else(|_| {
        tracing::warn!("{} does not answer, not sent", path.display());
        StatusCode::SERVICE_UNAVAILABLE.into_response()
    })
}

pub async fn file(
    State(state): State<AppState>,
    Path(file_id): Path<String>,
    req: Request,
) -> Response {
    serve(&state, &file_id, None, false, req).await
}

pub async fn subtitle(
    State(state): State<AppState>,
    Path((file_id, index)): Path<(String, u32)>,
    req: Request,
) -> Response {
    serve(&state, &file_id, Some(index), false, req).await
}

/// The `.sub` data file of a VobSub (`.idx`) subtitle.
pub async fn subtitle_companion(
    State(state): State<AppState>,
    Path((file_id, index)): Path<(String, u32)>,
    req: Request,
) -> Response {
    serve(&state, &file_id, Some(index), true, req).await
}

#[cfg(test)]
mod tests {
    use sppy_common::config::MediaRoot;
    use sppy_proto::ParticipantId;

    use super::*;
    use crate::library::OutsideLinks;

    /// A network drive that is gone holds up whoever reads from it; the films on the other
    /// drives play on.
    #[tokio::test]
    async fn a_folder_that_does_not_answer_leaves_the_others_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("film.mkv"), name).unwrap();
            MediaRoot { name: name.into(), path }
        };
        let (gone, fine) = (root("gone"), root("fine"));
        let places = SharedPlaces::new(&[gone.clone(), fine.clone()], OutsideLinks::LeftOut);
        let disks = Disks::default();
        let ask = async |root: &MediaRoot, wait| {
            let film = root.path.join("film.mkv");
            let req = Request::new(Body::empty());
            send_file(&disks, film, places.clone(), req, Duration::from_millis(wait)).await
        };
        // Opened before the drive went, and read from after that.
        let open = ask(&gone, 30_000).await;
        assert_eq!(open.status(), StatusCode::OK);
        let hanging = disks.of(&gone.path).unwrap().hang();
        let mut body = open.into_body().into_data_stream();
        let read = tokio::time::timeout(Duration::from_millis(200), body.next()).await;
        assert!(read.is_err(), "read with other threads than the folder's");
        assert_eq!(ask(&gone, 200).await.status(), StatusCode::SERVICE_UNAVAILABLE);

        let sent = ask(&fine, 30_000).await;
        assert_eq!(sent.status(), StatusCode::OK);
        assert_eq!(axum::body::to_bytes(sent.into_body(), 100).await.unwrap(), "fine");

        // The drive is back.
        drop(hanging);
        assert_eq!(body.next().await.unwrap().unwrap(), "gone");
        assert_eq!(ask(&gone, 30_000).await.status(), StatusCode::OK);
    }

    /// Someone who asks for the library again and again, reading nothing, is held to the
    /// downloads a participant may have.
    #[tokio::test]
    async fn a_library_being_sent_counts_among_the_downloads() {
        let (hub, _requests) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState {
            hub,
            clock: crate::clock::ServerClock::new(),
            ping_timeout_ms: 10_000,
            next_conn_id: Default::default(),
            media: Default::default(),
        };
        let who = (0, ParticipantId(1));
        state.media.sessions.write().unwrap().replace([("token", who)].into_iter());
        let listing = crate::listing::Listing::new(vec![]);
        *state.media.listing.write().unwrap() = Some(std::sync::Arc::new(listing));
        let ask = async || {
            let req = Request::builder().header(header::AUTHORIZATION, "Bearer token");
            library(State(state.clone()), req.body(Body::empty()).unwrap()).await
        };
        let mut unread = Vec::new();
        for _ in 0..crate::MAX_DOWNLOADS {
            unread.push(ask().await);
        }
        assert!(unread.iter().all(|r| r.status() == StatusCode::OK));
        assert_eq!(ask().await.status(), StatusCode::TOO_MANY_REQUESTS);
        unread.pop();
        assert_eq!(ask().await.status(), StatusCode::OK, "one given up makes room");
    }
}

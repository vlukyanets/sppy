//! `GET /media/{file_id}` and `GET /media/{file_id}/sub/{index}` with Range support.

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use super::AppState;
use crate::places::Place;

/// The session token of `Authorization: Bearer <token>`. Never taken from the URL: URLs
/// end up in players' titles and histories and in proxies' logs.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(token.trim())
}

async fn serve(
    state: &AppState,
    file_id: &str,
    sub: Option<u32>,
    companion: bool,
    req: Request,
) -> Response {
    if !bearer(req.headers()).is_some_and(|t| state.media.session_valid(t)) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if let Some(place) = req.extensions().get::<Place>() {
        place.promote();
    }
    let Some(path) = state.media.resolve(file_id, sub, companion) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match ServeFile::new(path).oneshot(req).await {
        Ok(res) => res.map(Body::new),
        Err(e) => match e {},
    }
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

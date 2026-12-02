//! HTTP layer: one axum router on one port.

mod media;
pub mod serve;
mod ws;

pub use ws::{MAX_MESSAGE_BURST, MAX_PENDING_CONNECTIONS, MAX_PENDING_PER_IP};

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use axum::Router;
use axum::routing::get;
use tokio::sync::{Semaphore, mpsc};

use crate::clock::ServerClock;
use crate::hub::HubInput;
use crate::media::SharedMedia;

#[derive(Clone)]
pub struct AppState {
    pub hub: mpsc::UnboundedSender<HubInput>,
    pub clock: ServerClock,
    pub ping_timeout_ms: u64,
    pub next_conn_id: Arc<AtomicU64>,
    pub media: Arc<SharedMedia>,
    /// Slots for connections that have not joined yet.
    pub pending: Arc<Semaphore>,
    /// Take plain connections besides encrypted ones.
    pub allow_unencrypted: bool,
    /// Connections waiting to join, per address.
    pub pending_per_ip: Arc<std::sync::Mutex<std::collections::HashMap<std::net::IpAddr, usize>>>,
}

/// Whether a request came over TLS; set by the server loop for every connection.
#[derive(Debug, Clone, Copy)]
pub struct Encrypted(pub bool);

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/ws", get(ws::upgrade))
        .route("/media/{file_id}", get(media::file))
        .route("/media/{file_id}/sub/{index}", get(media::subtitle))
        .route("/media/{file_id}/sub/{index}/companion", get(media::subtitle_companion))
        .layer(axum::middleware::from_fn_with_state(state.clone(), encrypted_only))
        .with_state(state)
}

/// With unencrypted connections off, a plain request is refused, with a header that tells
/// the app why (it then stops retrying and says what to do).
async fn encrypted_only(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let encrypted = req.extensions().get::<Encrypted>().is_some_and(|e| e.0);
    if state.allow_unencrypted || encrypted {
        return next.run(req).await;
    }
    (
        axum::http::StatusCode::FORBIDDEN,
        [(sppy_common::link::ENCRYPTION_REQUIRED_HEADER, "1")],
        "This server takes only encrypted (sppys://) links.\n",
    )
        .into_response()
}

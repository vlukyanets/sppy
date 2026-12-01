//! Media from a server with a pinned certificate reach the player through this relay: the
//! player reads plain HTTP from 127.0.0.1, the relay fetches it over TLS, checking the
//! certificate against the link (mpv and VLC cannot be told about the pin). Range
//! requests pass through, so seeking works as with a direct stream.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderName, StatusCode, header};
use axum::response::{IntoResponse, Response};
use tokio::task::JoinHandle;

/// Headers a media request and its answer carry over.
const REQUEST_HEADERS: [HeaderName; 3] = [header::RANGE, header::IF_RANGE, header::ACCEPT];
const RESPONSE_HEADERS: [HeaderName; 6] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::CONTENT_RANGE,
    header::ACCEPT_RANGES,
    header::LAST_MODIFIED,
    header::ETAG,
];

/// A running relay; it stops when dropped.
pub struct Relay {
    /// `http://127.0.0.1:<port>`: in place of the server's address in media URLs.
    pub base: String,
    task: JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Upstream {
    base: String,
    client: reqwest::Client,
}

/// Relay to `upstream` (`https://host:port`), whose certificate has `pin`. Needs a Tokio
/// runtime.
pub fn start(upstream: String, pin: &str) -> std::io::Result<Relay> {
    let client = reqwest::Client::builder()
        .use_preconfigured_tls(crate::tls::pinned_config(pin))
        .build()
        .map_err(std::io::Error::other)?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let base = format!("http://{}", listener.local_addr()?);
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let state = Arc::new(Upstream { base: upstream, client });
    let app = axum::Router::new().fallback(forward).with_state(state);
    let task = tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::debug!("media relay stopped: {e}");
        }
    });
    Ok(Relay { base, task })
}

async fn forward(State(up): State<Arc<Upstream>>, req: Request) -> Response {
    let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
    let mut out = up.client.request(req.method().clone(), format!("{}{path}", up.base));
    for name in REQUEST_HEADERS {
        if let Some(v) = req.headers().get(&name) {
            out = out.header(name, v);
        }
    }
    let res = match out.send().await {
        Ok(res) => res,
        Err(e) => {
            // The URL carries the session token: keep it out of the log.
            tracing::debug!("media relay: {}", crate::media::redact_tokens(&e.to_string()));
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };
    let mut answer = Response::builder().status(res.status());
    for name in RESPONSE_HEADERS {
        if let Some(v) = res.headers().get(&name) {
            answer = answer.header(name, v);
        }
    }
    answer
        .body(Body::from_stream(res.bytes_stream()))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

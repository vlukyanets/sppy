//! The server's media reach the player (and the app's downloads) through this relay: the
//! player reads plain HTTP from 127.0.0.1, the relay fetches it over TLS, checking the
//! certificate against the link's pin (mpv and VLC cannot be told about one), and adds the
//! session token as `Authorization`. So the URLs the player sees carry no token: they end
//! up in its titles, OSD, history and logs. Range requests pass through, so seeking works
//! as with a direct stream.

use std::sync::{Arc, RwLock};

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
    /// `http://127.0.0.1:<port>/<key>`: in place of the server's address in media URLs.
    /// Other programs on this computer do not know the random key, so they cannot fetch
    /// the server's media with this participant's token.
    pub base: String,
    token: Arc<RwLock<Option<String>>>,
    task: JoinHandle<()>,
}

impl Relay {
    /// The session token the requests carry from now on (a new one comes with every
    /// welcome); `None` until there is one.
    pub fn set_token(&self, token: Option<String>) {
        *self.token.write().expect("relay token") = token;
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Upstream {
    base: String,
    /// `/<key>`, the start of every path the relay answers.
    prefix: String,
    token: Arc<RwLock<Option<String>>>,
    client: reqwest::Client,
}

/// Relay to `upstream` (`https://host:port`), whose certificate has `pin` (with no pin, one
/// checked the usual way, e.g. behind a TLS proxy). Needs a Tokio runtime.
pub fn start(upstream: String, pin: Option<&str>) -> std::io::Result<Relay> {
    let client = match pin {
        Some(pin) => {
            reqwest::Client::builder().use_preconfigured_tls(crate::tls::pinned_config(pin))
        }
        None => reqwest::Client::builder(),
    }
    .build()
    .map_err(std::io::Error::other)?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let prefix = format!("/{}", random_key()?);
    let base = format!("http://{}{prefix}", listener.local_addr()?);
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let token = Arc::new(RwLock::new(None));
    let state = Arc::new(Upstream { base: upstream, prefix, token: token.clone(), client });
    let app = axum::Router::new().fallback(forward).with_state(state);
    let task = tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::debug!("media relay stopped: {e}");
        }
    });
    Ok(Relay { base, token, task })
}

/// 128 random bits, hex.
fn random_key() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| std::io::Error::other("no random numbers"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

async fn forward(State(up): State<Arc<Upstream>>, req: Request) -> Response {
    let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
    let Some(path) = path.strip_prefix(up.prefix.as_str()).filter(|p| p.starts_with('/')) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut out = up.client.request(req.method().clone(), format!("{}{path}", up.base));
    let token = up.token.read().expect("relay token").clone();
    if let Some(token) = token {
        out = out.bearer_auth(token);
    }
    for name in REQUEST_HEADERS {
        if let Some(v) = req.headers().get(&name) {
            out = out.header(name, v);
        }
    }
    let res = match out.send().await {
        Ok(res) => res,
        Err(e) => {
            tracing::debug!("media relay: {e}");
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

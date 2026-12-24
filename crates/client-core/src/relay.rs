//! The server's media reach the player (and the app's downloads) through this relay: the
//! player reads plain HTTP from 127.0.0.1, the relay fetches it over TLS, checking the
//! certificate against the link's pin (mpv and VLC cannot be told about one), and adds the
//! session token as `Authorization`. So the URLs the player sees carry no token: they end
//! up in its titles, OSD, history and logs. Range requests pass through, so seeking works
//! as with a direct stream.
//!
//! The relay also keeps a hostile server from having the player, or the relay itself,
//! connect anywhere else: redirects are not followed, and what is a playlist instead of a
//! video is not passed on ([`is_text`]).

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use tokio::task::JoinHandle;

use crate::connection::SessionToken;

/// Headers a media request and its answer carry over.
const REQUEST_HEADERS: [HeaderName; 3] = [header::RANGE, header::IF_RANGE, header::ACCEPT];
/// Not the content type: players read anything as a playlist if the server calls it one.
const RESPONSE_HEADERS: [HeaderName; 5] = [
    header::CONTENT_LENGTH,
    header::CONTENT_RANGE,
    header::ACCEPT_RANGES,
    header::LAST_MODIFIED,
    header::ETAG,
];

/// How much of the start of a file tells a video from a text.
const HEAD_BYTES: usize = 4096;
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";
/// The boxes an MP4 or MOV file can start with.
const MP4_BOXES: [&[u8]; 10] =
    [b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"pnot", b"styp", b"sidx", b"uuid"];
/// What players know a playlist by at its start, in lower case.
const PLAYLIST_STARTS: [&[u8]; 6] =
    [b"#extm3u", b"ffconcat", b"# mpv edl", b"[playlist]", b"[reference]", b"[internetshortcut]"];

fn is_utf16(head: &[u8]) -> bool {
    head.starts_with(b"\xFF\xFE") || head.starts_with(b"\xFE\xFF")
}

/// `head` without what players skip before they look at it.
fn text_start(head: &[u8]) -> &[u8] {
    let head = head.strip_prefix(UTF8_BOM).unwrap_or(head);
    let blank = |b: &u8| b.is_ascii_whitespace() || *b == b'\x0B';
    &head[head.iter().position(|b| !blank(b)).unwrap_or(head.len())..]
}

/// Starts that say nothing at first sight, as players look further on: any XML (DASH, ASX,
/// XSPF, smooth streaming), and a session description (SDP), which may have anything before
/// its address.
fn is_xml_or_sdp(head: &[u8]) -> bool {
    text_start(head).starts_with(b"<") || head.windows(7).any(|w| w == b"c=IN IP")
}

/// Whether `head` starts a video whose first bytes can be letters.
fn is_lettered_video(head: &[u8]) -> bool {
    let at = |i: usize, what: &[u8]| head.get(i..).is_some_and(|h| h.starts_with(what));
    // MPEG-TS: `G` starts each packet of 188 bytes, or of 192 with a time before it (M2TS).
    let packets = |first: usize, size: usize| at(first, b"G") && at(first + size, b"G");
    (at(0, b"RIFF") && at(8, b"AVI "))
        || at(0, b"OggS")
        || MP4_BOXES.iter().any(|kind| at(4, kind))
        || packets(0, 188)
        || packets(4, 192)
}

/// Whether a file that starts with `head` is not a video but a text. Every playlist format
/// is one (M3U and HLS, PLS, ASX, DASH, EDL, cue sheets, SDP…), and players open what it
/// lists. They know most by their first letters, whatever follows those; the others they
/// look for up to the first zero byte, which every video has early on.
fn is_text(head: &[u8]) -> bool {
    if head.is_empty() {
        return false;
    }
    let start = text_start(head);
    let letters = start.iter().take(4).all(|b| matches!(b, b'\t' | b'\n' | b'\r' | b' '..=b'~'));
    is_utf16(head)
        || is_xml_or_sdp(head)
        || (letters && !is_lettered_video(head))
        || !head.contains(&0)
}

/// Subtitles are texts; none of the kinds the server has starts like a playlist, and none
/// is XML.
fn is_playlist(head: &[u8]) -> bool {
    // UTF-16: what matters here is ASCII, every other byte of which is zero.
    let ascii: Vec<u8>;
    let head = if is_utf16(head) {
        ascii = head[2..].iter().copied().filter(|b| *b != 0).collect();
        &ascii
    } else {
        head
    };
    let start = text_start(head);
    is_xml_or_sdp(head)
        || PLAYLIST_STARTS
            .iter()
            .any(|p| start.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p)))
}

/// Whether a range (`bytes=5-` asked for, `bytes 5-9/10` answered) starts past the start.
fn starts_later(range: Option<&HeaderValue>) -> bool {
    range
        .and_then(|v| v.to_str().ok()?.strip_prefix("bytes")?.get(1..)?.split('-').next())
        .and_then(|start| start.trim().parse::<u64>().ok())
        .is_some_and(|start| start > 0)
}

/// A running relay; it stops when dropped.
pub struct Relay {
    /// `http://127.0.0.1:<port>/<key>`: in place of the server's address in media URLs.
    /// Other programs on this computer do not know the random key, so they cannot fetch
    /// the server's media with this participant's token.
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
    /// `/<key>`, the start of every path the relay answers.
    prefix: String,
    token: SessionToken,
    client: reqwest::Client,
}

/// Relay to `upstream` (`https://host:port`), whose certificate has `pin` (with no pin, one
/// checked the usual way, e.g. behind a TLS proxy); the requests carry `token`. Needs a
/// Tokio runtime.
pub fn start(upstream: String, pin: Option<&str>, token: SessionToken) -> std::io::Result<Relay> {
    let client = match pin {
        Some(pin) => {
            reqwest::Client::builder().use_preconfigured_tls(crate::tls::pinned_config(pin))
        }
        None => reqwest::Client::builder(),
    }
    // The server's files are its own to send: a redirect would have this computer ask
    // whatever the server names, in the local network too.
    .redirect(reqwest::redirect::Policy::none())
    .build()
    .map_err(std::io::Error::other)?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let prefix = format!("/{}", random_key()?);
    let base = format!("http://{}{prefix}", listener.local_addr()?);
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let state = Arc::new(Upstream { base: upstream, prefix, token, client });
    let app = axum::Router::new().fallback(forward).with_state(state);
    let task = tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::debug!("media relay stopped: {e}");
        }
    });
    Ok(Relay { base, task })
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
    if let Some(token) = up.token.get() {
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
    // A part from the middle on tells nothing; but only if it was asked for as well.
    let checked = res.status().is_success()
        && !(starts_later(req.headers().get(header::RANGE))
            && starts_later(res.headers().get(header::CONTENT_RANGE)));
    let mut body = res.bytes_stream();
    let mut head = Vec::new();
    if checked {
        while head.len() < HEAD_BYTES {
            match body.next().await {
                Some(Ok(chunk)) => head.extend_from_slice(&chunk),
                Some(Err(e)) => {
                    tracing::debug!("media relay: {e}");
                    return StatusCode::BAD_GATEWAY.into_response();
                }
                None => break,
            }
        }
        let refused = if path.contains("/sub/") { is_playlist(&head) } else { is_text(&head) };
        if refused {
            tracing::warn!("the server sent a text or a playlist in place of media; refused");
            return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
        }
    }
    let head = futures_util::stream::iter([Ok(axum::body::Bytes::from(head))]);
    answer
        .body(Body::from_stream(head.chain(body)))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

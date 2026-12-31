//! The server's media reach the player (and the app's downloads) through this relay: the
//! player reads plain HTTP from 127.0.0.1, the relay fetches it over TLS, checking the
//! certificate against the link's pin (mpv and VLC cannot be told about one), and adds the
//! session token as `Authorization`. So the URLs the player sees carry no token: they end
//! up in its titles, OSD, history and logs. Range requests pass through, so seeking works
//! as with a direct stream.
//!
//! The relay also keeps a hostile server from having the player, or the relay itself,
//! connect anywhere else: redirects are not followed, and what is a playlist instead of a
//! video is not passed on ([`is_no_video`]).

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode, header};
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

/// How much of the start of a file tells a video from something else.
const HEAD_BYTES: usize = 4096;
/// Text subtitles are looked through up to here: more than players themselves do.
const TEXT_BYTES: usize = 2 * 1024 * 1024;
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";
/// Matroska and WebM, ASF (WMV), FLV, Ogg, MPEG program and video streams.
const VIDEO_STARTS: [&[u8]; 6] = [
    b"\x1A\x45\xDF\xA3",
    b"\x30\x26\xB2\x75\x8E\x66\xCF\x11",
    b"FLV",
    b"OggS",
    b"\0\0\x01",
    b"\0\0\0\x01",
];
/// The boxes an MP4 or MOV file can start with.
const MP4_BOXES: [&[u8]; 10] =
    [b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"pnot", b"styp", b"sidx", b"uuid"];
/// What players know a playlist by at its start, in lower case.
const PLAYLIST_STARTS: [&[u8]; 6] =
    [b"#extm3u", b"ffconcat", b"# mpv edl", b"[playlist]", b"[reference]", b"[internetshortcut]"];

/// Playlists players know by something further on: a session description (SDP) by its
/// address, SGI's by its server.
const ANYWHERE: [&[u8]; 2] = [b"c=IN IP", b"sgiNameServerHost="];
/// Archives and packed files: gzip, compress, ZIP, RAR, 7z, xz, bzip2, zstd, lz4, CAB.
const PACKED: [&[u8]; 10] = [
    b"\x1F\x8B",
    b"\x1F\x9D",
    b"PK",
    b"Rar!",
    b"7z\xBC\xAF",
    b"\xFD7zXZ",
    b"BZh",
    b"\x28\xB5\x2F\xFD",
    b"\x04\x22\x4D\x18",
    b"MSCF",
];

fn is_utf16(head: &[u8]) -> bool {
    head.starts_with(b"\xFF\xFE") || head.starts_with(b"\xFE\xFF")
}

/// `head` without what players skip before they look at it.
fn text_start(head: &[u8]) -> &[u8] {
    let head = head.strip_prefix(UTF8_BOM).unwrap_or(head);
    let blank = |b: &u8| b.is_ascii_whitespace() || *b == b'\x0B';
    &head[head.iter().position(|b| !blank(b)).unwrap_or(head.len())..]
}

/// Any XML (DASH, ASX, XSPF, smooth streaming).
fn is_xml(head: &[u8]) -> bool {
    text_start(head).starts_with(b"<")
}

fn contains(head: &[u8], what: &[u8]) -> bool {
    head.windows(what.len()).any(|w| w.eq_ignore_ascii_case(what))
}

/// What a player could look for anywhere, or unpack: it would open what it finds inside.
fn hides_a_playlist(head: &[u8]) -> bool {
    ANYWHERE.iter().any(|w| contains(head, w)) || PACKED.iter().any(|p| head.starts_with(p))
}

/// Whether `head` starts like one of the kinds of video the server has
/// (`sppy_common::media::VIDEO_EXTS`), whatever its extension says.
fn starts_like_a_video(head: &[u8]) -> bool {
    let at = |i: usize, what: &[u8]| head.get(i..).is_some_and(|h| h.starts_with(what));
    // MPEG-TS: `G` starts each packet of 188 bytes, or of 192 with a time before it (M2TS).
    let packets = |first: usize, size: usize| at(first, b"G") && at(first + size, b"G");
    VIDEO_STARTS.iter().any(|v| head.starts_with(v))
        || (at(0, b"RIFF") && at(8, b"AVI "))
        || (MP4_BOXES.iter().any(|kind| at(4, kind)) && !is_xml(head))
        || packets(0, 188)
        // The time can be any bytes, those of XML too; but no XML has a zero byte, and the
        // header of a packet that starts a file does.
        || (packets(4, 192) && (!is_xml(head) || head[..8].contains(&0)))
}

/// Whether a file that starts with `head` is something else than a video: a playlist most
/// of all, as players open what it lists, or an archive, as they look for one inside. A
/// list of what videos start with, not of what else there is: that has no end. The kinds
/// whose first bytes are free to choose need the other checks as well. Texts players look
/// through up to the first zero byte, which every video has early on.
fn is_no_video(head: &[u8]) -> bool {
    !head.is_empty() && (!starts_like_a_video(head) || hides_a_playlist(head) || !head.contains(&0))
}

/// Subtitles are texts of many kinds (and VobSub pictures), but none the server has starts
/// like a playlist, is XML or an archive.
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
    is_xml(head)
        || hides_a_playlist(head)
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
    /// The server itself, for the app's own requests.
    pub(crate) upstream: Upstream,
    task: JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The server, asked with the pin check and the session token.
#[derive(Clone)]
pub(crate) struct Upstream {
    base: String,
    token: SessionToken,
    client: reqwest::Client,
}

impl Upstream {
    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        let out = self.client.request(method, format!("{}{path}", self.base));
        match self.token.get() {
            Some(token) => out.bearer_auth(token),
            None => out,
        }
    }

    pub(crate) fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.request(Method::GET, path)
    }
}

struct Relaying {
    upstream: Upstream,
    /// `/<key>`, the start of every path the relay answers.
    prefix: String,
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
    // The connection to the server does not go through a proxy either.
    .no_proxy()
    .build()
    .map_err(std::io::Error::other)?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let prefix = format!("/{}", random_key()?);
    let base = format!("http://{}{prefix}", listener.local_addr()?);
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let upstream = Upstream { base: upstream, token, client };
    let state = Arc::new(Relaying { upstream: upstream.clone(), prefix });
    let app = axum::Router::new().fallback(forward).with_state(state);
    let task = tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::debug!("media relay stopped: {e}");
        }
    });
    Ok(Relay { base, upstream, task })
}

/// 128 random bits, hex.
fn random_key() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| std::io::Error::other("no random numbers"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

async fn forward(State(up): State<Arc<Relaying>>, req: Request) -> Response {
    let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
    let Some(path) = path.strip_prefix(up.prefix.as_str()).filter(|p| p.starts_with('/')) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut out = up.upstream.request(req.method().clone(), path);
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
    let subtitle = path.contains("/sub/");
    if checked {
        // Players look through a text up to its first zero byte.
        let mut is_text = subtitle;
        while head.len() < HEAD_BYTES || (is_text && head.len() < TEXT_BYTES) {
            match body.next().await {
                Some(Ok(chunk)) => {
                    is_text &= !chunk.contains(&0);
                    head.extend_from_slice(&chunk);
                }
                Some(Err(e)) => {
                    tracing::debug!("media relay: {e}");
                    return StatusCode::BAD_GATEWAY.into_response();
                }
                None => break,
            }
        }
        let refused = if subtitle { is_playlist(&head) } else { is_no_video(&head) };
        if refused {
            tracing::warn!("the server sent something else in place of media; refused");
            return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
        }
    }
    let head = futures_util::stream::iter([Ok(axum::body::Bytes::from(head))]);
    answer
        .body(Body::from_stream(head.chain(body)))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

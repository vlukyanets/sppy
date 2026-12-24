//! The relay between the player and the server's media: what a hostile server must not be
//! able to do through it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect};
use axum::routing::get;
use sppy_client_core::relay::{self, Relay};

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

/// A relay to a server that answers `/media/x` and `/media/x/sub/0` with `body`.
async fn relay_to(body: &'static [u8]) -> Relay {
    let file = move |headers: HeaderMap| async move {
        let start = headers
            .get(header::RANGE)
            .and_then(|r| r.to_str().ok()?.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok());
        match start {
            Some(start) => {
                let range = format!("bytes {start}-{}/{}", body.len() - 1, body.len());
                let headers = [(header::CONTENT_RANGE, range)];
                (StatusCode::PARTIAL_CONTENT, headers, &body[start..]).into_response()
            }
            None => ([(header::CONTENT_TYPE, "audio/x-mpegurl")], body).into_response(),
        }
    };
    let app = Router::new().route("/media/x", get(file)).route("/media/x/sub/0", get(file));
    relay::start(serve(app).await, None, Default::default()).unwrap()
}

async fn fetch(relay: &Relay, path: &str, range: Option<&str>) -> (u16, Vec<u8>) {
    let mut req = reqwest::Client::new().get(format!("{}{path}", relay.base));
    if let Some(range) = range {
        req = req.header("Range", range);
    }
    let res = req.send().await.unwrap();
    (res.status().as_u16(), res.bytes().await.unwrap().to_vec())
}

/// Otherwise the server could have this computer ask others in its network, or itself.
#[tokio::test]
async fn redirects_are_not_followed() {
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let inside = serve(Router::new().fallback(move || async move {
        count.fetch_add(1, Ordering::SeqCst);
        "private"
    }))
    .await;
    let to = format!("{inside}/admin");
    let app = Router::new().fallback(move || async move { Redirect::temporary(&to) });
    let relay = relay::start(serve(app).await, None, Default::default()).unwrap();
    let (status, body) = fetch(&relay, "/media/x", None).await;
    assert_eq!(asked.load(Ordering::SeqCst), 0, "the other server was asked");
    assert!(!(200..300).contains(&status), "{status}");
    assert_ne!(body, b"private");
}

/// Players open what a playlist lists: the server would decide what they connect to.
#[tokio::test]
async fn a_playlist_in_place_of_a_video_does_not_reach_the_player() {
    for playlist in [
        &b"#EXTM3U\nhttp://127.0.0.1/\n"[..],
        b"\xEF\xBB\xBF#EXTM3U\nhttp://127.0.0.1/\n",
        b"\r\n [playlist]\nFile1=http://127.0.0.1/\n",
        b"# mpv EDL v0\nhttp://127.0.0.1/\n",
        b"ffconcat version 1.0\nfile http://127.0.0.1/\n",
        b"<?xml version=\"1.0\"?><MPD></MPD>",
        b"v=0\r\nc=IN IP4 127.0.0.1\r\n",
        b"FILE",
        // One byte no text has does not make it a video.
        b"#EXTM3U\n#\x01\nhttp://127.0.0.1/\n",
        b"#EXTM3U\n#\x00\nhttp://127.0.0.1/\n",
        b"\x0C\x0B#EXTM3U\nhttp://127.0.0.1/\n",
        b"[playlist]\n\xFF\nFile1=http://127.0.0.1/\n",
        // Players look for these anywhere in the text.
        b"<!--\xC3\xA9--><MPD></MPD>",
        b"\x01\x02\x03\nc=IN IP4 127.0.0.1\r\n",
        b"\x01\x02\x03 no video is without a zero byte",
        // Not a text, and no video either: players unpack these and read what is inside.
        b"\x1F\x8B\x08\0\0\0\0\0\0\x03 a packed playlist",
        b"PK\x03\x04\x14\0\0\0 a playlist in an archive",
        // The time in a gzip file is free to choose: this one looks like an MP4 box.
        b"\x1F\x8B\x08\0free\0\x03 a packed playlist",
        // VLC looks for this one further on.
        b"\x01\0\0\nsgiNameServerHost=127.0.0.1\nrtsp://127.0.0.1/\n",
        b"\x1A\x45\xDF\xA3\0\nSGINameServerHost=127.0.0.1\nrtsp://127.0.0.1/\n",
        b"\0\0\0\0 nothing known",
    ] {
        let relay = relay_to(playlist).await;
        for range in [None, Some("bytes=0-")] {
            let (status, body) = fetch(&relay, "/media/x", range).await;
            let what = String::from_utf8_lossy(playlist);
            assert_eq!(status, 415, "{what:?} {range:?}");
            assert!(body.is_empty(), "{what:?} {range:?}");
        }
    }
}

/// Three packets of 188 bytes, each starting with `G`.
const TS: &[u8] = &{
    let mut ts = [0u8; 3 * 188];
    let mut packet = 0;
    while packet < 3 {
        ts[packet * 188] = b'G';
        ts[packet * 188 + 1] = b'A';
        ts[packet * 188 + 2] = b' ';
        ts[packet * 188 + 3] = b'0';
        packet += 1;
    }
    ts
};

/// Two packets of 192 bytes: a time, which can be any bytes, before each `G`.
const M2TS: &[u8] = &{
    let mut ts = [0u8; 2 * 192];
    ts[0] = b'<';
    ts[4] = b'G';
    ts[192 + 4] = b'G';
    ts
};

#[tokio::test]
async fn a_video_passes_whole_and_in_parts() {
    // Matroska, MP4, a RIFF file whose size happens to be letters, and an MPEG-TS packet
    // whose header does.
    for video in [
        &b"\x1A\x45\xDF\xA3\x01\x00\x00\x00\x00\x00\x00\x23 and the rest"[..],
        b"\x00\x00\x00\x20ftypisom\x00\x00\x02\x00 and the rest",
        b"RIFFABCDAVI LIST\x00\x10\x00\x00 and the rest",
        TS,
        M2TS,
        b"\x30\x26\xB2\x75\x8E\x66\xCF\x11 and the rest\0",
        b"FLV\x01\x05\0\0\0\x09 and the rest",
        b"\0\0\x01\xBA and the rest",
        b"OggS\0\x02 and the rest",
        b"",
    ] {
        let relay = relay_to(video).await;
        assert_eq!(fetch(&relay, "/media/x", None).await, (200, video.to_vec()));
        if !video.is_empty() {
            // From the middle on, a part may well look like text.
            let part = fetch(&relay, "/media/x", Some("bytes=17-")).await;
            assert_eq!(part, (206, video[17..].to_vec()));
        }
    }
}

/// The type a server claims would make a player read anything as a playlist.
#[tokio::test]
async fn the_claimed_type_does_not_reach_the_player() {
    let relay = relay_to(b"\x1A\x45\xDF\xA3\0\nhttp://127.0.0.1/\n").await;
    let res = reqwest::get(format!("{}/media/x", relay.base)).await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers().get(header::CONTENT_TYPE), None);
}

/// Players look for the address through all of a text.
fn sdp_with_a_late_address() -> &'static [u8] {
    let sdp = format!("v=0\r\n{}c=IN IP4 127.0.0.1\r\n", "a=x\r\n".repeat(10_000));
    Box::leak(sdp.into_bytes().into_boxed_slice())
}

/// Subtitles are text; those that are a playlist are not subtitles.
#[tokio::test]
async fn subtitles_pass_unless_they_are_a_playlist() {
    for subtitle in [
        &b"1\n00:00:01,000 --> 00:00:02,000\n<i>hi</i>\n"[..],
        b"\xEF\xBB\xBFWEBVTT\n",
        b"[Script Info]\n",
        b"# VobSub index file, v7\n",
        b"\x00\x00\x01\xBA the pictures of one",
        b"\xFF\xFE1\0\n\0",
    ] {
        let relay = relay_to(subtitle).await;
        assert_eq!(fetch(&relay, "/media/x/sub/0", None).await, (200, subtitle.to_vec()));
    }
    for playlist in [
        &b"#EXTM3U\n#EXT-X-VERSION:3\nhttp://127.0.0.1/\n"[..],
        b"\x0C#EXTM3U\nhttp://127.0.0.1/\n",
        b"\xFF\xFE#\0E\0X\0T\0M\x003\0U\0\n\0",
        b"# mpv EDL v0\nhttp://127.0.0.1/\n",
        b"[Playlist]\nFile1=http://127.0.0.1/\n",
        b"[Reference]\nRef1=http://127.0.0.1/\n",
        b"[InternetShortcut]\nURL=http://127.0.0.1/\n",
        b"<MPD></MPD>",
        b"<?xml version=\"1.0\"?><!-- far from here --><MPD></MPD>",
        b"<asx version=\"3.0\"></asx>",
        b"v=0\r\nc=IN IP4 127.0.0.1\r\n",
        sdp_with_a_late_address(),
        b"\x1F\x8B\x08\0\0\0\0\0\0\x03 a packed playlist",
        b"PK\x03\x04\x14\0\0\0 a playlist in an archive",
        b"\x01\0\0\nsgiNameServerHost=127.0.0.1\nrtsp://127.0.0.1/\n",
    ] {
        let relay = relay_to(playlist).await;
        let what = String::from_utf8_lossy(playlist);
        assert_eq!(fetch(&relay, "/media/x/sub/0", None).await.0, 415, "{what:?}");
    }
}

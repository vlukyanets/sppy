//! How an item reaches the player: stream URL, local file, or (later) a download (spec §7.1).

use std::path::PathBuf;

use sppy_common::text::one_line;
use sppy_common::weblink::WebLink;
pub use sppy_player_types::MediaSource;
use sppy_proto::{Item, Source, Subtitle};

#[derive(Debug, Clone, PartialEq)]
pub enum Resolved {
    /// Play from the network (server media URL or any URL).
    Stream { media: MediaSource, subtitles: Vec<MediaSource> },
    /// Play a file on this machine (subtitles may still come from the server).
    Local { path: PathBuf, subtitles: Vec<MediaSource> },
    /// Not playable yet (waiting for a download).
    Wait,
    /// A link to a site not trusted yet: ask before the player connects to it.
    Ask { site: String },
    /// Not decided yet: a local copy may exist, but the item's fingerprint (or the scan of
    /// my folders) is still missing.
    Identify,
    /// Refused to open (e.g. not an http(s) URL).
    Rejected { reason: String },
}

/// Hosts of video sites whose links play without asking, if [`is_plain`]. Each is named,
/// their other subdomains are not covered: yt-dlp follows some of those
/// (`consent.youtube.com`, `w.soundcloud.com`) to any address the link names, also one in the
/// home network.
pub const KNOWN_VIDEO_SITES: &[&str] = &[
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "youtu.be",
    "vimeo.com",
    "www.vimeo.com",
    "player.vimeo.com",
    "twitch.tv",
    "www.twitch.tv",
    "m.twitch.tv",
    "clips.twitch.tv",
    "dailymotion.com",
    "www.dailymotion.com",
    "bilibili.com",
    "www.bilibili.com",
    "m.bilibili.com",
    "soundcloud.com",
    "www.soundcloud.com",
    "m.soundcloud.com",
];

/// Whether nothing after the host of `link` can name another site. yt-dlp has extractors that
/// look for their own site's name anywhere in a link, and then follow an address in it:
/// `https://www.twitch.tv/x?a.ign.com/…&url=…` leads to that address, not to Twitch. A name
/// has a dot, an address a dot or a colon, and either can be written with `%`.
fn is_plain(link: &WebLink) -> bool {
    !link.after_host().contains(['.', ':', '%'])
}

pub fn is_known_site(host: &str) -> bool {
    KNOWN_VIDEO_SITES.contains(&host)
}

/// Whether `link` plays without asking: a video of a known site, or anything on one the user
/// trusts or a subdomain of it.
pub fn plays_unasked(link: &WebLink, trusted: &[String]) -> bool {
    let site = link.host();
    let covers = |domain: &String| {
        let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
        !domain.is_empty()
            && (site == domain || site.strip_suffix(&domain).is_some_and(|sub| sub.ends_with('.')))
    };
    (is_known_site(site) && is_plain(link)) || trusted.iter().any(covers)
}

/// What the UI sends for a typed link: `youtube.com/…` becomes `https://youtube.com/…`.
pub fn normalize_url(input: &str) -> String {
    let t = input.trim();
    if t.contains("://") { t.to_owned() } else { format!("https://{t}") }
}

/// Order subtitles for the player, whose first one is shown: labels matching the preferred
/// languages first (in preference order; a language matches any `.`-separated token of the
/// label by prefix, so `ru` matches `ru.forced` and `3.russian`), then unlabeled ones, then the
/// rest. Without preferences the order is kept.
pub fn order_subtitles(subs: &[Subtitle], preferred: &[String]) -> Vec<Subtitle> {
    let prefs: Vec<String> =
        preferred.iter().map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty()).collect();
    if prefs.is_empty() {
        return subs.to_vec();
    }
    let rank = |s: &Subtitle| match &s.label {
        None => prefs.len(),
        Some(label) => {
            let label = label.to_lowercase();
            prefs
                .iter()
                .position(|p| label.split('.').any(|token| token.starts_with(p.as_str())))
                .unwrap_or(prefs.len() + 1)
        }
    };
    let mut out = subs.to_vec();
    out.sort_by_key(rank);
    out
}

/// Media URL of a library file, at the relay's `base` (the client's relay): it carries no
/// token, the relay adds it.
pub fn file_url(base: &str, file_id: &str) -> String {
    format!("{base}/media/{file_id}")
}

/// URL of a file's external subtitle.
pub fn subtitle_url(base: &str, file_id: &str, index: u32) -> String {
    format!("{base}/media/{file_id}/sub/{index}")
}

/// The `.sub` data file of a VobSub (`.idx`) subtitle.
pub fn companion_url(base: &str, file_id: &str, index: u32) -> String {
    format!("{base}/media/{file_id}/sub/{index}/companion")
}

/// VobSub (`.idx` + `.sub`): ffmpeg finds the `.sub` by swapping the extension of the `.idx`
/// file name, which cannot work for a URL with a query, so these are played from local files.
pub fn is_vobsub(s: &Subtitle) -> bool {
    s.ext.eq_ignore_ascii_case("idx")
}

/// Streaming source of an item (a scheme-less "URL" is a local path).
pub fn stream_source(base: &str, item: &Item) -> Resolved {
    match &item.source {
        Source::File { file_id } => Resolved::Stream {
            media: MediaSource::Url(file_url(base, &file_id.0)),
            subtitles: item
                .subtitles
                .iter()
                .map(|s| MediaSource::Url(subtitle_url(base, &file_id.0, s.index)))
                .collect(),
        },
        // Other schemes (local paths, `edl://`, `av://`, `file://`, …) would let any
        // controller make everyone's player open arbitrary local resources. The player gets
        // the link in the form that was checked.
        Source::Url { url } => match WebLink::parse(url) {
            Some(link) => {
                Resolved::Stream { media: MediaSource::Link(link.into()), subtitles: Vec::new() }
            }
            None => Resolved::Rejected {
                reason: format!("Only plain http(s) links can be played: {}", one_line(url, 200)),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use sppy_proto::*;

    use super::*;

    fn item(source: Source, subs: u32) -> Item {
        Item {
            item_id: ItemId(1),
            source,
            title: "t".into(),
            duration_ms: None,
            fingerprint: None,
            subtitles: (0..subs)
                .map(|index| Subtitle { index, label: None, ext: "srt".into() })
                .collect(),
            added_by: ParticipantId(1),
            watched: false,
        }
    }

    #[test]
    fn file_item_streams_from_server() {
        let i = item(Source::File { file_id: FileId("0123456789abcdef".into()) }, 2);
        let r = stream_source("http://h:8740", &i);
        assert_eq!(
            r,
            Resolved::Stream {
                media: MediaSource::Url("http://h:8740/media/0123456789abcdef".into()),
                subtitles: vec![
                    MediaSource::Url("http://h:8740/media/0123456789abcdef/sub/0".into()),
                    MediaSource::Url("http://h:8740/media/0123456789abcdef/sub/1".into()),
                ],
            }
        );
    }

    /// A link someone added is a `Link`, which the player may resolve with yt-dlp; the
    /// server's own files stay plain URLs. The server may have let a bad one through (an older
    /// server, or an old playlist): it is checked again, and the player gets exactly what was
    /// checked. With the spaces around it, mpv would take it for a file name.
    #[test]
    fn the_player_gets_only_checked_links() {
        for (link, played) in [
            ("https://y/v", Some("https://y/v")),
            (" \thttps://y/v \n", Some("https://y/v")),
            ("HTTPS://Example.org:443/v", Some("https://example.org/v")),
            ("https://youtube.com\\@evil.example/v", None),
            ("/srv/a.mkv", None),
            ("youtube.com/watch?v=x", None),
            ("edl://a.mkv", None),
            ("av://lavfi:testsrc", None),
            ("file:///etc/passwd", None),
        ] {
            let found = stream_source("http://h:1", &item(Source::Url { url: link.into() }, 0));
            match played {
                Some(url) => {
                    let media = MediaSource::Link(url.into());
                    assert_eq!(found, Resolved::Stream { media, subtitles: vec![] }, "{link:?}");
                }
                None => assert!(matches!(found, Resolved::Rejected { .. }), "{link:?}: {found:?}"),
            }
        }
    }

    #[test]
    fn known_sites_and_trusted_ones_with_their_subdomains() {
        let trusted = vec!["Example.org".to_owned()];
        let is_trusted_site = |site: &str, trusted: &[String]| {
            plays_unasked(&WebLink::parse(&format!("https://{site}/v")).unwrap(), trusted)
        };
        for ok in [
            "youtube.com",
            "www.youtube.com",
            "m.youtube.com",
            "youtu.be",
            "example.org",
            "cdn.example.org",
        ] {
            assert!(is_trusted_site(ok, &trusted), "{ok}");
        }
        for ask in
            ["notyoutube.com", "youtube.com.evil.example", "example.org.evil", "evil.example"]
        {
            assert!(!is_trusted_site(ask, &trusted), "{ask}");
        }
        // Pages there send yt-dlp on to whatever address the link names.
        for ask in ["consent.youtube.com", "w.soundcloud.com", "player.soundcloud.com"] {
            assert!(!is_trusted_site(ask, &trusted), "{ask}");
        }
        assert!(!is_trusted_site("example.org", &[]));
    }

    #[test]
    fn normalize_url_adds_https() {
        assert_eq!(normalize_url("youtube.com/watch?v=x"), "https://youtube.com/watch?v=x");
        assert_eq!(normalize_url("  http://a/b "), "http://a/b");
    }
}

#[cfg(test)]
mod order_tests {
    use sppy_proto::Subtitle;

    use super::*;

    fn sub(index: u32, label: Option<&str>) -> Subtitle {
        Subtitle { index, label: label.map(str::to_owned), ext: "srt".into() }
    }

    fn order(subs: &[Subtitle], prefs: &[&str]) -> Vec<u32> {
        let prefs: Vec<String> = prefs.iter().map(|s| s.to_string()).collect();
        order_subtitles(subs, &prefs).iter().map(|s| s.index).collect()
    }

    #[test]
    fn subtitles_are_ordered_by_preference() {
        let subs =
            [sub(1, Some("en")), sub(2, None), sub(3, Some("ru.forced")), sub(4, Some("de"))];
        assert_eq!(order(&subs, &["ru", "en"]), vec![3, 1, 2, 4], "then without a label");
        assert_eq!(order(&subs, &["EN"]), vec![1, 2, 3, 4]);
        assert_eq!(order(&subs, &[]), vec![1, 2, 3, 4], "no preference");
        // The start of any part of the label.
        let subs = [sub(1, Some("2.english")), sub(2, Some("3.russian"))];
        assert_eq!(order(&subs, &["ru"]), vec![2, 1]);
    }
}

//! Links to the web that participants add to the playlist. The check and the player must
//! see the same link: a string that sppy, mpv, ffmpeg and yt-dlp would read differently
//! (`https://youtube.com\@evil.example/`) could open a site nobody was asked about. So a
//! link is taken only if it is plain, and from then on only in its normalized form.

/// The longest link taken: real video links are far shorter.
pub const MAX_LINK_CHARS: usize = 4096;

/// A link that was checked, in its normalized form (`url` crate's serialization: lowercased
/// host, punycode, no default port): everyone reads it the same way.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WebLink {
    url: String,
    host: String,
}

impl WebLink {
    /// `None`: another scheme than http(s), no host, a user name or password, a backslash,
    /// whitespace or control characters inside, or too long.
    pub fn parse(input: &str) -> Option<WebLink> {
        let text = input.trim();
        if text.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') {
            return None;
        }
        let url = url::Url::parse(text).ok()?;
        let plain = matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none();
        let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
        let url = String::from(url);
        (plain && !host.is_empty() && url.chars().count() <= MAX_LINK_CHARS)
            .then_some(WebLink { url, host })
    }

    pub fn as_str(&self) -> &str {
        &self.url
    }

    /// Its port, path, query and fragment.
    pub fn after_host(&self) -> &str {
        let start = self.url.find("://").map_or(0, |i| i + 3) + self.host.len();
        self.url.get(start..).unwrap_or_default()
    }

    /// The site it leads to, lowercase without a trailing dot (`www.youtube.com`).
    pub fn host(&self) -> &str {
        &self.host
    }
}

impl From<WebLink> for String {
    fn from(link: WebLink) -> String {
        link.url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn web_link(input: &str) -> Option<String> {
        WebLink::parse(input).map(String::from)
    }

    fn link_host(input: &str) -> Option<String> {
        WebLink::parse(input).map(|l| l.host().to_owned())
    }

    #[test]
    fn plain_links_are_taken_in_their_normal_form() {
        assert_eq!(
            web_link(" https://www.YouTube.com/watch?v=x ").as_deref(),
            Some("https://www.youtube.com/watch?v=x")
        );
        assert_eq!(web_link("HTTP://example.org:80/a").as_deref(), Some("http://example.org/a"));
        assert_eq!(
            web_link("https://пример.рф/v").as_deref(),
            Some("https://xn--e1afmkfd.xn--p1ai/v")
        );
        assert_eq!(web_link("https://[2001:db8::1]/v").as_deref(), Some("https://[2001:db8::1]/v"));
    }

    /// Each of these is read with another host by yt-dlp or ffmpeg than by sppy.
    #[test]
    fn links_others_could_read_differently_are_refused() {
        for bad in [
            "https://youtube.com\\@evil.example/v",
            "https://youtube.com\t@evil.example/v",
            "https://youtube.com @evil.example/v",
            "https://youtube.com@evil.example/v",
            "https://user:pass@example.org/v",
            "https://example.org/a\nb",
        ] {
            assert_eq!(web_link(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn only_http_links_with_a_host() {
        for bad in [
            "/srv/a.mkv",
            "youtube.com/watch",
            "file:///etc/passwd",
            "edl://a",
            "https://",
            "https://./v",
            "av://lavfi:testsrc",
            "javascript:alert(1)",
        ] {
            assert_eq!(web_link(bad), None, "{bad:?}");
        }
        assert_eq!(web_link(&format!("https://example.org/{}", "a".repeat(MAX_LINK_CHARS))), None);
    }

    #[test]
    fn what_comes_after_the_host() {
        for (url, rest) in [
            ("https://example.org", "/"),
            ("http://example.org:8080/a?b#c", ":8080/a?b#c"),
            ("https://[2001:db8::1]/v", "/v"),
            // The host is told without its dot.
            ("https://example.org./v", "./v"),
        ] {
            assert_eq!(WebLink::parse(url).unwrap().after_host(), rest, "{url}");
        }
    }

    #[test]
    fn the_host_is_the_one_everyone_connects_to() {
        assert_eq!(link_host("https://www.YouTube.com./watch").as_deref(), Some("www.youtube.com"));
        assert_eq!(link_host("https://203.0.113.5/v").as_deref(), Some("203.0.113.5"));
        assert_eq!(link_host("https://youtube.com\\@evil.example/v"), None);
    }
}

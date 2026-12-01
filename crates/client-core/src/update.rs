//! Is there a newer sppy? Asked of GitHub's releases only when the person wants it (a
//! setting, or "Check now"); nothing about them is sent but the app's version.

use std::time::Duration;

/// The newest published release of sppy.
pub const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/vlukyanets/sppy/releases/latest";

/// The version of this build.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Without the leading `v` of the tag: `0.4.1`.
    pub version: String,
    /// The release page, to download it from.
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheck {
    Newer(Release),
    UpToDate,
    Failed(String),
}

/// The release in GitHub's answer for the latest release.
pub fn parse_latest(json: &str) -> Option<Release> {
    #[derive(serde::Deserialize)]
    struct Latest {
        tag_name: String,
        html_url: String,
    }
    let latest: Latest = serde_json::from_str(json).ok()?;
    let version = latest.tag_name.trim_start_matches('v').to_owned();
    numbers(&version)?;
    Some(Release { version, url: latest.html_url })
}

/// `major.minor.patch`, numbers only (no pre-releases: GitHub's "latest" has none).
fn numbers(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.').map(|p| p.parse::<u64>().ok());
    let v = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(v)
}

/// Whether `candidate` is a later version than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (numbers(candidate), numbers(current)) {
        (Some(c), Some(cur)) => c > cur,
        _ => false,
    }
}

/// Ask `url` (GitHub's latest-release API) whether there is something newer than `current`.
pub async fn check(url: &str, current: &str) -> UpdateCheck {
    match latest(url).await {
        Ok(r) if is_newer(&r.version, current) => UpdateCheck::Newer(r),
        Ok(_) => UpdateCheck::UpToDate,
        Err(e) => UpdateCheck::Failed(e),
    }
}

async fn latest(url: &str) -> Result<Release, String> {
    let client = reqwest::Client::builder()
        .user_agent(format!("sppy/{CURRENT}"))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let res = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("cannot reach GitHub: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("GitHub answered {}", res.status()));
    }
    let body = res.text().await.map_err(|e| format!("cannot read GitHub's answer: {e}"))?;
    parse_latest(&body).ok_or_else(|| "GitHub's answer has no version in it".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(is_newer("0.4.1", "0.4.0"));
        assert!(is_newer("0.10.0", "0.9.9"), "not as text");
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("0.4.0", "0.4.0"));
        assert!(!is_newer("0.3.9", "0.4.0"));
        assert!(!is_newer("0.5.0-rc1", "0.4.0"), "not a release version");
        assert!(!is_newer("garbage", "0.4.0"));
    }

    #[test]
    fn the_release_is_read_from_githubs_answer() {
        let json = r#"{"tag_name":"v0.4.1","html_url":"https://github.com/vlukyanets/sppy/releases/tag/v0.4.1","name":"x","assets":[]}"#;
        assert_eq!(
            parse_latest(json),
            Some(Release {
                version: "0.4.1".into(),
                url: "https://github.com/vlukyanets/sppy/releases/tag/v0.4.1".into()
            })
        );
        assert_eq!(parse_latest(r#"{"tag_name":"nightly","html_url":"u"}"#), None);
        assert_eq!(parse_latest(r#"{"message":"Not Found"}"#), None);
    }

    /// A server answering every request with `status` and `body`; its URL.
    async fn answering(status: &'static str, body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(reply.as_bytes()).await;
            }
        });
        format!("http://{addr}/latest")
    }

    #[tokio::test]
    async fn check_says_whether_there_is_something_newer() {
        let url = answering("200 OK", r#"{"tag_name":"v9.0.0","html_url":"https://r"}"#).await;
        assert_eq!(
            check(&url, "0.4.0").await,
            UpdateCheck::Newer(Release { version: "9.0.0".into(), url: "https://r".into() })
        );
        let url = answering("200 OK", r#"{"tag_name":"v0.4.0","html_url":"https://r"}"#).await;
        assert_eq!(check(&url, "0.4.0").await, UpdateCheck::UpToDate);
        let url = answering("403 Forbidden", r#"{"message":"rate limited"}"#).await;
        assert!(matches!(check(&url, "0.4.0").await, UpdateCheck::Failed(e) if e.contains("403")));
    }
}

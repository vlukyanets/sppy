//! Is there a newer sppy? Asked of GitHub's releases only when the person wants it (a
//! setting, or "Check now"); nothing about them is sent but the app's version. An install
//! made by the Windows installer also fetches the new installer from there, checked
//! against the release's SHA256SUMS.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// The newest published release of sppy.
pub const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/vlukyanets/sppy/releases/latest";

/// The page of the newest release, for downloading it by hand.
pub const RELEASES_URL: &str = "https://github.com/vlukyanets/sppy/releases/latest";

/// The version of this build.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Without the leading `v` of the tag: `0.4.1`.
    pub version: String,
    /// The release page, to download it from.
    pub url: String,
    /// The app's Windows installer in the release, with the checksums to check it by.
    pub installer: Option<Installer>,
}

/// Where a release's installer is downloaded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installer {
    /// The file name, as listed in SHA256SUMS: `sppy-v0.6.0-windows-x86_64.msi`.
    pub name: String,
    pub url: String,
    /// The release's SHA256SUMS.
    pub sums_url: String,
}

/// The name of the app's installer in the release of `version`.
pub fn installer_name(version: &str) -> String {
    format!("sppy-v{version}-windows-x86_64.msi")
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
        #[serde(default)]
        assets: Vec<Asset>,
    }
    #[derive(serde::Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
    }
    let latest: Latest = serde_json::from_str(json).ok()?;
    let version = latest.tag_name.trim_start_matches('v').to_owned();
    numbers(&version)?;
    let url_of = |name: &str| {
        latest.assets.iter().find(|a| a.name == name).map(|a| a.browser_download_url.clone())
    };
    let name = installer_name(&version);
    let installer = match (url_of(&name), url_of("SHA256SUMS")) {
        (Some(url), Some(sums_url)) => Some(Installer { name, url, sums_url }),
        _ => None,
    };
    Some(Release { version, url: latest.html_url, installer })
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
    let client = client(reqwest::Client::builder().timeout(Duration::from_secs(15)))?;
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

fn client(builder: reqwest::ClientBuilder) -> Result<reqwest::Client, String> {
    builder.user_agent(format!("sppy/{CURRENT}")).build().map_err(|e| e.to_string())
}

/// Download `installer` into `dir` (emptied first: it holds only the newest one) and check
/// it against the release's SHA256SUMS; the path of the checked file.
pub async fn download_installer(installer: &Installer, dir: &Path) -> Result<PathBuf, String> {
    // No overall timeout: the installer is several megabytes on any connection.
    let client = client(
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30)),
    )?;
    let sums = get(&client, &installer.sums_url).await?.text().await.map_err(|e| e.to_string())?;
    let expected = sum_of(&sums, &installer.name)
        .ok_or_else(|| format!("SHA256SUMS of the release has no {}", installer.name))?;

    let _ = tokio::fs::remove_dir_all(dir).await;
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let part = dir.join(format!("{}.part", installer.name));
    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(|e| format!("cannot create {}: {e}", part.display()))?;
    let mut res = get(&client, &installer.url).await?;
    let mut digest = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    while let Some(chunk) = res.chunk().await.map_err(|e| format!("download failed: {e}"))? {
        digest.update(&chunk);
        tokio::io::AsyncWriteExt::write_all(&mut file, &chunk)
            .await
            .map_err(|e| format!("cannot write {}: {e}", part.display()))?;
    }
    tokio::io::AsyncWriteExt::flush(&mut file).await.map_err(|e| e.to_string())?;
    drop(file);
    let got = hex(digest.finish().as_ref());
    if got != expected {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(format!("{} does not match SHA256SUMS", installer.name));
    }
    let path = dir.join(&installer.name);
    tokio::fs::rename(&part, &path).await.map_err(|e| e.to_string())?;
    Ok(path)
}

async fn get(client: &reqwest::Client, url: &str) -> Result<reqwest::Response, String> {
    let res = client.get(url).send().await.map_err(|e| format!("cannot reach GitHub: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("GitHub answered {} for {url}", res.status()));
    }
    Ok(res)
}

/// The SHA-256 of `data` in lowercase hex, as SHA256SUMS has it.
pub fn sha256_hex(data: &[u8]) -> String {
    hex(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, data).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The checksum of `name` in a SHA256SUMS file (`sha256sum` output), in lowercase hex.
fn sum_of(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        // `sha256sum -b` marks binary files with `*`.
        let file = file.trim_start().trim_start_matches('*');
        let hash = hash.to_ascii_lowercase();
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then_some(hash)
    })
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
                url: "https://github.com/vlukyanets/sppy/releases/tag/v0.4.1".into(),
                installer: None,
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
            UpdateCheck::Newer(Release {
                version: "9.0.0".into(),
                url: "https://r".into(),
                installer: None
            })
        );
        let url = answering("200 OK", r#"{"tag_name":"v0.4.0","html_url":"https://r"}"#).await;
        assert_eq!(check(&url, "0.4.0").await, UpdateCheck::UpToDate);
        let url = answering("403 Forbidden", r#"{"message":"rate limited"}"#).await;
        assert!(matches!(check(&url, "0.4.0").await, UpdateCheck::Failed(e) if e.contains("403")));
    }
    #[test]
    fn the_installer_and_checksums_are_read_from_the_assets() {
        let json = r#"{"tag_name":"v0.6.0","html_url":"https://r","assets":[
            {"name":"sppy-v0.6.0-linux-x86_64.tar.gz","browser_download_url":"https://d/l"},
            {"name":"sppy-v0.6.0-windows-x86_64.msi","browser_download_url":"https://d/msi"},
            {"name":"SHA256SUMS","browser_download_url":"https://d/sums"}]}"#;
        assert_eq!(
            parse_latest(json).unwrap().installer,
            Some(Installer {
                name: "sppy-v0.6.0-windows-x86_64.msi".into(),
                url: "https://d/msi".into(),
                sums_url: "https://d/sums".into(),
            })
        );
        // Without the checksums the installer is not offered: nothing to check it by.
        let json = r#"{"tag_name":"v0.6.0","html_url":"https://r","assets":[
            {"name":"sppy-v0.6.0-windows-x86_64.msi","browser_download_url":"https://d/msi"}]}"#;
        assert_eq!(parse_latest(json).unwrap().installer, None);
    }

    #[test]
    fn a_checksum_is_found_by_file_name() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let sums = format!("{a}  sppy-v1-linux.tar.gz\n{b} *sppy-v1.msi\nshort  x.msi\n");
        assert_eq!(sum_of(&sums, "sppy-v1-linux.tar.gz"), Some(a));
        assert_eq!(sum_of(&sums, "sppy-v1.msi"), Some("b".repeat(64)));
        assert_eq!(sum_of(&sums, "x.msi"), None, "not a SHA-256");
        assert_eq!(sum_of(&sums, "sppy-v1"), None);
    }

    /// A server answering each path in `files` with its contents (404 otherwise); its URL.
    async fn serving(files: Vec<(&'static str, Vec<u8>)>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request.split_whitespace().nth(1).unwrap_or("").to_owned();
                let (status, body) = match files.iter().find(|(p, _)| *p == path) {
                    Some((_, body)) => ("200 OK", body.clone()),
                    None => ("404 Not Found", Vec::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(&body).await;
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn the_installer_is_downloaded_and_checked() {
        let msi = b"pretend this is an installer".repeat(10_000);
        let name = installer_name("9.0.0");
        let good = format!("{}  {name}\n", sha256_hex(&msi));
        let bad = format!("{}  {name}\n", sha256_hex(b"something else"));
        let base = serving(vec![
            ("/msi", msi.clone()),
            ("/good", good.into_bytes()),
            ("/bad", bad.into_bytes()),
            ("/other", format!("{}  other.msi\n", sha256_hex(&msi)).into_bytes()),
        ])
        .await;
        let dir = tempfile::tempdir().unwrap();
        let update_dir = dir.path().join("update");
        let installer = |sums: &str| Installer {
            name: name.clone(),
            url: format!("{base}/msi"),
            sums_url: format!("{base}/{sums}"),
        };

        // An older download is cleared away.
        std::fs::create_dir_all(&update_dir).unwrap();
        std::fs::write(update_dir.join("sppy-v8.0.0-windows-x86_64.msi"), b"old").unwrap();
        let path = download_installer(&installer("good"), &update_dir).await.unwrap();
        assert_eq!(path, update_dir.join(&name));
        assert_eq!(std::fs::read(&path).unwrap(), msi);
        assert_eq!(std::fs::read_dir(&update_dir).unwrap().count(), 1);

        let e = download_installer(&installer("bad"), &update_dir).await.unwrap_err();
        assert!(e.contains("does not match"), "{e}");
        assert_eq!(std::fs::read_dir(&update_dir).unwrap().count(), 0, "nothing unchecked is left");

        let e = download_installer(&installer("other"), &update_dir).await.unwrap_err();
        assert!(e.contains("has no"), "{e}");
        let e = download_installer(&installer("missing"), &update_dir).await.unwrap_err();
        assert!(e.contains("404"), "{e}");
    }
}

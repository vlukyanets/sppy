//! The user's yt-dlp settings, for both players: mpv runs yt-dlp itself (its ytdl_hook gets
//! them as options), links for VLC are resolved by sppy (see `vlc::ytdlp`).

use std::path::PathBuf;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct YtDlpSetup {
    /// The program; `None` leaves the search to the player (mpv also looks next to itself,
    /// for VLC it is `yt-dlp` in `PATH`).
    pub path: Option<PathBuf>,
    /// The tallest video to pick (720 = at most 720p); `None` = the best there is.
    pub max_height: Option<u32>,
    /// More yt-dlp options in their long form, e.g. `--cookies-from-browser firefox`.
    pub options: Vec<String>,
}

/// The format to ask yt-dlp for; `None` = the player's default (the best video and audio).
pub fn format(max_height: Option<u32>) -> Option<String> {
    max_height.map(|h| format!("bestvideo[height<=?{h}]+bestaudio/best[height<=?{h}]"))
}

/// `options` as the name/value pairs mpv passes on (`--ytdl-raw-options`): `--name value`,
/// `--name=value` or a lone `--flag`. mpv adds the dashes itself, so only long options work.
pub fn raw_options(options: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    let mut words = options.iter().peekable();
    while let Some(word) = words.next() {
        let Some(option) = word.strip_prefix("--").filter(|o| !o.is_empty()) else {
            return Err(if word.starts_with('-') && word != "--" {
                format!("{word}: use the long form of yt-dlp options (--format, not -f)")
            } else {
                format!("{word}: not an option; options start with --")
            });
        };
        let pair = match option.split_once('=') {
            Some((name, value)) => (name.to_owned(), value.to_owned()),
            None => {
                let value = words.next_if(|w| !w.starts_with('-')).cloned().unwrap_or_default();
                (option.to_owned(), value)
            }
        };
        pairs.push(pair);
    }
    Ok(pairs)
}

/// mpv's arguments for `setup`. Options that are no valid long options are left out (the
/// settings window does not save them; this guards a hand-edited client.toml).
pub fn mpv_args(setup: &YtDlpSetup) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(path) = &setup.path {
        args.push(format!("--script-opts-append=ytdl_hook-ytdl_path={}", path.display()));
    }
    if let Some(format) = format(setup.max_height) {
        args.push(format!("--ytdl-format={format}"));
    }
    match raw_options(&setup.options) {
        // -append takes the value as it is, commas and all.
        Ok(pairs) => args
            .extend(pairs.into_iter().map(|(k, v)| format!("--ytdl-raw-options-append={k}={v}"))),
        Err(e) => tracing::warn!("yt-dlp options left out: {e}"),
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_format_caps_the_height_only_when_asked() {
        assert_eq!(format(None), None);
        assert_eq!(
            format(Some(720)).as_deref(),
            Some("bestvideo[height<=?720]+bestaudio/best[height<=?720]")
        );
    }

    #[test]
    fn options_become_name_value_pairs() {
        let pairs = raw_options(&strings(&[
            "--cookies-from-browser",
            "firefox",
            "--no-check-certificates",
            "--add-header=Referer: x",
            "--sleep-requests",
            "1",
        ]))
        .unwrap();
        let pairs: Vec<(&str, &str)> =
            pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            pairs,
            [
                ("cookies-from-browser", "firefox"),
                ("no-check-certificates", ""),
                ("add-header", "Referer: x"),
                ("sleep-requests", "1"),
            ]
        );
    }

    #[test]
    fn short_options_and_stray_words_are_refused() {
        let short = raw_options(&strings(&["-f", "best"])).unwrap_err();
        assert!(short.contains("-f"), "{short}");
        assert!(short.contains("long form"), "{short}");
        let stray = raw_options(&strings(&["firefox"])).unwrap_err();
        assert!(stray.contains("firefox"), "{stray}");
        assert!(raw_options(&strings(&["--"])).is_err(), "a bare -- names nothing");
    }

    #[test]
    fn mpv_gets_only_what_was_set() {
        assert!(mpv_args(&YtDlpSetup::default()).is_empty());
        let setup = YtDlpSetup {
            path: Some(PathBuf::from("/opt/yt dlp/yt-dlp")),
            max_height: Some(1080),
            options: strings(&["--cookies-from-browser", "firefox"]),
        };
        assert_eq!(
            mpv_args(&setup),
            strings(&[
                "--script-opts-append=ytdl_hook-ytdl_path=/opt/yt dlp/yt-dlp",
                "--ytdl-format=bestvideo[height<=?1080]+bestaudio/best[height<=?1080]",
                "--ytdl-raw-options-append=cookies-from-browser=firefox",
            ])
        );
        let broken = YtDlpSetup { options: strings(&["-f", "best"]), ..YtDlpSetup::default() };
        assert!(mpv_args(&broken).is_empty(), "invalid options are left out");
    }
}

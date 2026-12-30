//! A proxy set for the whole system (`http_proxy`) is for the internet. The players would
//! ask it for the server's media too, which they read from 127.0.0.1: it cannot reach that,
//! and would learn the key of the address.

const THIS_COMPUTER: &str = "127.0.0.1";

/// What to add to a player's environment. Its links still go through the proxy.
pub(crate) fn exception() -> [(&'static str, String); 2] {
    // The lower-case one counts where both are read, and mpv knows only that.
    let set = ["no_proxy", "NO_PROXY"].into_iter().find_map(|name| std::env::var(name).ok());
    let value = with_this_computer(set.as_deref().unwrap_or_default());
    [("no_proxy", value.clone()), ("NO_PROXY", value)]
}

/// Whether VLC may be told of the proxy. On Linux it asks libproxy's program `proxy`, which
/// minds the exceptions. Without it, VLC takes `http_proxy` for every address: then links
/// have to do without the proxy, or the server's media would be asked of it.
pub(crate) fn vlc_knows_exceptions() -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("proxy").is_file()))
}

fn with_this_computer(no_proxy: &str) -> String {
    match no_proxy.trim() {
        "" => THIS_COMPUTER.into(),
        // Everything already; only on its own does yt-dlp take it so.
        "*" => "*".into(),
        hosts => format!("{hosts},{THIS_COMPUTER}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_users_own_exceptions_stay() {
        assert_eq!(with_this_computer(""), "127.0.0.1");
        assert_eq!(with_this_computer("example.org, .lan"), "example.org, .lan,127.0.0.1");
        assert_eq!(with_this_computer("*"), "*");
    }
}

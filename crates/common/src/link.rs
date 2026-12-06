//! Server addresses and invite links (spec §7.3).
//!
//! `sppys://host[:port]/<token>[#<pin>]` → `wss://…/ws` + `https://…`; a bare
//! `host[:port]` is the same without a token. Links are always encrypted: the old plain
//! `sppy://` ones are refused with a word on what to do.

use std::net::{IpAddr, UdpSocket};

use sppy_proto::DEFAULT_PORT;

/// Header of the 403 answer to a plain connection when the server takes only encrypted
/// ones: apps before 0.6.2, which still had `sppy://` links, then say so instead of
/// retrying.
pub const ENCRYPTION_REQUIRED_HEADER: &str = "sppy-encryption-required";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAddress {
    pub host: String,
    pub port: u16,
    pub token: Option<String>,
    /// `#<pin>` of the link: the server's own certificate (see [`cert_pin`]), checked
    /// against it instead of a certificate authority. Without one, the certificate is
    /// checked the usual way (a TLS proxy with a domain of its own).
    pub pin: Option<String>,
}

/// What a link pins of the server's certificate: its BLAKE3 hash, base64url (43 chars).
pub fn cert_pin(cert_der: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(blake3::hash(cert_der).as_bytes())
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("invalid server address: {0}")]
    Invalid(String),
    #[error(
        "sppy:// links are not encrypted, and sppy no longer takes them: ask for a new \
         link (sppys://)"
    )]
    Unencrypted,
}

pub fn parse_address(s: &str) -> Result<ServerAddress, LinkError> {
    let err = || LinkError::Invalid(s.to_owned());
    let s = s.trim();
    if s.is_empty() || s.contains(char::is_whitespace) {
        return Err(err());
    }
    let rest = if let Some(r) = s.strip_prefix("sppys://") {
        r
    } else if s.starts_with("sppy://") {
        return Err(LinkError::Unencrypted);
    } else if s.contains("://") {
        return Err(err());
    } else {
        s
    };
    let (rest, pin) = match rest.split_once('#') {
        Some((_, "")) => return Err(err()),
        Some((r, pin)) => (r, Some(pin.to_owned())),
        None => (rest, None),
    };
    let (authority, token) = match rest.split_once('/') {
        Some((_, t)) if t.contains('/') => return Err(err()),
        Some((a, "")) => (a, None),
        Some((a, t)) => (a, Some(t.to_owned())),
        None => (rest, None),
    };
    let (host, port) = if let Some(after) = authority.strip_prefix('[') {
        let (host, tail) = after.split_once(']').ok_or_else(err)?;
        let port = match tail {
            "" => DEFAULT_PORT,
            t => t.strip_prefix(':').ok_or_else(err)?.parse().map_err(|_| err())?,
        };
        (host.to_owned(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_owned(), p.parse().map_err(|_| err())?),
            None => (authority.to_owned(), DEFAULT_PORT),
        }
    };
    // A pin is the server's TLS certificate, and it goes with the token it guards.
    if host.is_empty() || (pin.is_some() && token.is_none()) {
        return Err(err());
    }
    Ok(ServerAddress { host, port, token, pin })
}

impl ServerAddress {
    fn host_port(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub fn ws_url(&self) -> String {
        format!("wss://{}/ws", self.host_port())
    }

    pub fn http_base(&self) -> String {
        format!("https://{}", self.host_port())
    }

    pub fn to_link(&self) -> String {
        match (&self.token, &self.pin) {
            (Some(t), Some(pin)) => format!("sppys://{}/{t}#{pin}", self.host_port()),
            (Some(t), None) => format!("sppys://{}/{t}", self.host_port()),
            (None, _) => format!("sppys://{}", self.host_port()),
        }
    }
}

/// `sppys://<public address or fallback ip>:<port>/<token>#<pin>`, pinning this server's
/// certificate. `public_address` may be `host`, `host:port` or `sppys://host[:port]`: the
/// last is a TLS proxy with a real certificate, so the link goes without the pin. An old
/// `sppy://host` is taken as the bare host: links are encrypted all the same.
pub fn invite_link(
    public_address: Option<&str>,
    port: u16,
    token: &str,
    fallback_ip: Option<IpAddr>,
    pin: &str,
) -> String {
    let public = public_address
        .map(|p| {
            let p = p.trim();
            p.strip_prefix("sppy://").unwrap_or(p)
        })
        .filter(|s| !s.is_empty());
    let proxy = public.is_some_and(|p| p.starts_with("sppys://"));
    let mut addr = match public.and_then(|p| parse_address(p).ok()) {
        Some(mut a) => {
            let explicit_port = public.is_some_and(|p| {
                let authority = p.split("://").last().unwrap_or(p);
                authority.rsplit_once(':').is_some_and(|(_, port)| port.parse::<u16>().is_ok())
            });
            if !explicit_port {
                a.port = port;
            }
            a
        }
        None => ServerAddress {
            host: fallback_ip.map_or_else(|| "127.0.0.1".to_owned(), |ip| ip.to_string()),
            port,
            token: None,
            pin: None,
        },
    };
    addr.pin = (!proxy).then(|| pin.to_owned());
    addr.token = Some(token.to_owned());
    addr.to_link()
}

/// The address other machines most likely reach us at (no packets are sent).
pub fn first_non_loopback_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_sppys_link() {
        let a = parse_address("sppys://box.ts.net:9000/abc").unwrap();
        assert_eq!(
            a,
            ServerAddress {
                host: "box.ts.net".into(),
                port: 9000,
                token: Some("abc".into()),
                pin: None,
            }
        );
        assert_eq!(a.ws_url(), "wss://box.ts.net:9000/ws");
        assert_eq!(a.http_base(), "https://box.ts.net:9000");
        assert_eq!(a.to_link(), "sppys://box.ts.net:9000/abc");
    }

    #[test]
    fn parse_sppys_default_port() {
        let a = parse_address("sppys://h/tok").unwrap();
        assert_eq!(a.ws_url(), "wss://h:8740/ws");
        assert_eq!(a.token.as_deref(), Some("tok"));
    }

    #[test]
    fn parse_bare_host() {
        let a = parse_address("  10.0.0.5  ").unwrap();
        assert_eq!(
            a,
            ServerAddress { host: "10.0.0.5".into(), port: 8740, token: None, pin: None }
        );
        assert_eq!(parse_address("myhost:1234").unwrap().port, 1234);
        assert_eq!(a.to_link(), "sppys://10.0.0.5:8740");
    }

    #[test]
    fn parse_ipv6_bracketed() {
        let a = parse_address("sppys://[fd7a::1]:8740/t").unwrap();
        assert_eq!(a.host, "fd7a::1");
        assert_eq!(a.ws_url(), "wss://[fd7a::1]:8740/ws");
        assert_eq!(a.to_link(), "sppys://[fd7a::1]:8740/t");
    }

    /// `#<pin>`: the server's own certificate, checked against the link instead of a
    /// certificate authority.
    #[test]
    fn parse_pinned_link() {
        let a = parse_address("sppys://203.0.113.7:8740/tok#PIN_x-1").unwrap();
        assert_eq!((a.token.as_deref(), a.pin.as_deref()), (Some("tok"), Some("PIN_x-1")));
        assert_eq!(a.to_link(), "sppys://203.0.113.7:8740/tok#PIN_x-1");
        assert_eq!(parse_address("sppys://h/tok").unwrap().pin, None);
    }

    #[test]
    fn trailing_slash_means_no_token() {
        assert_eq!(parse_address("sppys://h:1/").unwrap().token, None);
    }

    /// Links of apps before 0.6.2 that carried the room unencrypted: refused, with what to
    /// do instead of "invalid".
    #[test]
    fn unencrypted_links_are_refused_with_a_reason() {
        for old in ["sppy://box.ts.net:8740/tok", "sppy://192.168.1.20/t", "sppy://h"] {
            assert_eq!(parse_address(old), Err(LinkError::Unencrypted), "{old}");
        }
        assert!(LinkError::Unencrypted.to_string().contains("ask for a new link (sppys://)"));
    }

    #[test]
    fn reject_garbage() {
        for bad in [
            "",
            "sppys://",
            "http://h/t",
            "sppys://h:notaport/t",
            "sppys://h:70000/t",
            "a b",
            "sppys://[::1/t",
            "sppys://h/t/extra",
            "sppys://h/t#",
            // A pin goes with the token it guards.
            "sppys://h#PIN",
        ] {
            assert!(
                matches!(parse_address(bad), Err(LinkError::Invalid(_))),
                "{bad:?} should be rejected"
            );
        }
    }
}

#[cfg(test)]
mod invite_tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use super::*;

    #[test]
    fn link_prefers_public_address() {
        let ip = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)));
        assert_eq!(
            invite_link(Some("box.ts.net:9000"), 8740, "tok", ip, "PIN"),
            "sppys://box.ts.net:9000/tok#PIN"
        );
    }

    #[test]
    fn public_address_without_port_uses_listen_port() {
        assert_eq!(
            invite_link(Some("box.ts.net"), 8741, "tok", None, "PIN"),
            "sppys://box.ts.net:8741/tok#PIN"
        );
        assert_eq!(
            invite_link(Some("  "), 8741, "tok", None, "PIN"),
            "sppys://127.0.0.1:8741/tok#PIN"
        );
    }

    /// `sppys://` in the public address is a proxy with a real certificate: no pin.
    #[test]
    fn a_proxy_link_goes_without_the_pin() {
        assert_eq!(
            invite_link(Some("sppys://proxy.example.org"), 8740, "t", None, "PIN"),
            "sppys://proxy.example.org:8740/t"
        );
    }

    /// A public address of the time of `sppy://` links still names the host; the link is
    /// encrypted all the same.
    #[test]
    fn an_old_plain_public_address_gives_an_encrypted_link() {
        let ip = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)));
        assert_eq!(invite_link(Some("sppy://box"), 8740, "t", ip, "PIN"), "sppys://box:8740/t#PIN");
        assert_eq!(
            invite_link(Some("sppy://box:9000"), 8740, "t", ip, "PIN"),
            "sppys://box:9000/t#PIN"
        );
    }

    #[test]
    fn link_falls_back_to_ip() {
        let v4 = Some(IpAddr::V4(Ipv4Addr::new(100, 64, 1, 2)));
        assert_eq!(invite_link(None, 8740, "tok", v4, "P"), "sppys://100.64.1.2:8740/tok#P");
        let v6 = Some(IpAddr::V6(Ipv6Addr::new(0xfd7a, 0, 0, 0, 0, 0, 0, 1)));
        assert_eq!(invite_link(None, 8740, "tok", v6, "P"), "sppys://[fd7a::1]:8740/tok#P");
        assert_eq!(invite_link(None, 8740, "tok", None, "P"), "sppys://127.0.0.1:8740/tok#P");
    }
}

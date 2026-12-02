//! Server addresses and invite links (spec §7.3).
//!
//! `sppy://host[:port]/<token>` → `ws://…/ws` + `http://…`;
//! `sppys://host[:port]/<token>` → `wss://…/ws` + `https://…`; a bare `host[:port]` has no token.

use std::net::{IpAddr, UdpSocket};

use sppy_proto::DEFAULT_PORT;

/// Header of the 403 answer to a plain (`sppy://`) connection when the server takes only
/// encrypted ones: the app then says so instead of retrying.
pub const ENCRYPTION_REQUIRED_HEADER: &str = "sppy-encryption-required";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAddress {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    pub token: Option<String>,
    /// `#<pin>` of the link: the server's own certificate (see [`cert_pin`]), checked
    /// against it instead of a certificate authority. Only with `secure`.
    pub pin: Option<String>,
}

/// What a link pins of the server's certificate: its BLAKE3 hash, base64url (43 chars).
pub fn cert_pin(cert_der: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(blake3::hash(cert_der).as_bytes())
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid server address: {0}")]
pub struct LinkError(String);

pub fn parse_address(s: &str) -> Result<ServerAddress, LinkError> {
    let err = || LinkError(s.to_owned());
    let s = s.trim();
    if s.is_empty() || s.contains(char::is_whitespace) {
        return Err(err());
    }
    let (secure, rest) = if let Some(r) = s.strip_prefix("sppys://") {
        (true, r)
    } else if let Some(r) = s.strip_prefix("sppy://") {
        (false, r)
    } else if s.contains("://") {
        return Err(err());
    } else {
        (false, s)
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
    if host.is_empty() || (pin.is_some() && (!secure || token.is_none())) {
        return Err(err());
    }
    Ok(ServerAddress { secure, host, port, token, pin })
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
        let scheme = if self.secure { "wss" } else { "ws" };
        format!("{scheme}://{}/ws", self.host_port())
    }

    pub fn http_base(&self) -> String {
        let scheme = if self.secure { "https" } else { "http" };
        format!("{scheme}://{}", self.host_port())
    }

    /// Plain `sppy://` to a host that is not on this machine, the local network or a
    /// Tailscale network: the token, chat and media go over the internet unencrypted.
    pub fn unencrypted_over_internet(&self) -> bool {
        !self.secure && !is_private_host(&self.host)
    }

    pub fn to_link(&self) -> String {
        let scheme = if self.secure { "sppys" } else { "sppy" };
        match (&self.token, &self.pin) {
            (Some(t), Some(pin)) => format!("{scheme}://{}/{t}#{pin}", self.host_port()),
            (Some(t), None) => format!("{scheme}://{}/{t}", self.host_port()),
            (None, _) => format!("{scheme}://{}", self.host_port()),
        }
    }
}

/// This machine, the local network, or a Tailscale network (which encrypts by itself).
fn is_private_host(host: &str) -> bool {
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            let [a, b, ..] = ip.octets();
            let tailscale = a == 100 && (64..128).contains(&b);
            ip.is_loopback() || ip.is_private() || ip.is_link_local() || tailscale
        }
        Ok(IpAddr::V6(ip)) => {
            let first = ip.segments()[0];
            let unique_local = first & 0xFE00 == 0xFC00;
            let link_local = first & 0xFFC0 == 0xFE80;
            ip.is_loopback() || unique_local || link_local
        }
        Err(_) => {
            let name = host.trim_end_matches('.').to_ascii_lowercase();
            !name.contains('.')
                || [".local", ".lan", ".home.arpa", ".internal", ".ts.net"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
        }
    }
}

/// `sppy://<public address or fallback ip>:<port>/<token>`.
/// `public_address` may be `host`, `host:port` or a full `sppy(s)://host[:port]` link.
pub fn invite_link(
    public_address: Option<&str>,
    port: u16,
    token: &str,
    fallback_ip: Option<IpAddr>,
    pin: Option<&str>,
) -> String {
    let public = public_address.map(str::trim).filter(|s| !s.is_empty());
    // `sppys://` in the public address is a proxy with a real certificate, `sppy://` asks
    // for no TLS: the link says so, without the pin. Otherwise the link pins this server.
    let scheme_given = public.is_some_and(|p| p.contains("://"));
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
            secure: false,
            host: fallback_ip.map_or_else(|| "127.0.0.1".to_owned(), |ip| ip.to_string()),
            port,
            token: None,
            pin: None,
        },
    };
    if !scheme_given && let Some(pin) = pin {
        addr.secure = true;
        addr.pin = Some(pin.to_owned());
    }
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
    fn parse_sppy_link() {
        let a = parse_address("sppy://box.ts.net:9000/abc").unwrap();
        assert_eq!(
            a,
            ServerAddress {
                secure: false,
                host: "box.ts.net".into(),
                port: 9000,
                token: Some("abc".into()),
                pin: None,
            }
        );
        assert_eq!(a.ws_url(), "ws://box.ts.net:9000/ws");
        assert_eq!(a.http_base(), "http://box.ts.net:9000");
        assert_eq!(a.to_link(), "sppy://box.ts.net:9000/abc");
    }

    #[test]
    fn parse_sppys_default_port() {
        let a = parse_address("sppys://h/tok").unwrap();
        assert_eq!(a.ws_url(), "wss://h:8740/ws");
        assert_eq!(a.http_base(), "https://h:8740");
        assert_eq!(a.token.as_deref(), Some("tok"));
    }

    #[test]
    fn parse_bare_host() {
        let a = parse_address("  10.0.0.5  ").unwrap();
        assert_eq!(
            a,
            ServerAddress {
                secure: false,
                host: "10.0.0.5".into(),
                port: 8740,
                token: None,
                pin: None
            }
        );
        assert_eq!(parse_address("myhost:1234").unwrap().port, 1234);
        assert_eq!(a.to_link(), "sppy://10.0.0.5:8740");
    }

    #[test]
    fn parse_ipv6_bracketed() {
        let a = parse_address("sppy://[fd7a::1]:8740/t").unwrap();
        assert_eq!(a.host, "fd7a::1");
        assert_eq!(a.ws_url(), "ws://[fd7a::1]:8740/ws");
        assert_eq!(a.to_link(), "sppy://[fd7a::1]:8740/t");
    }

    /// `#<pin>`: the server's own certificate, checked against the link instead of a
    /// certificate authority. Over TLS, and the player is not told about it.
    #[test]
    fn parse_pinned_link() {
        let a = parse_address("sppys://203.0.113.7:8740/tok#PIN_x-1").unwrap();
        assert_eq!(
            (a.secure, a.token.as_deref(), a.pin.as_deref()),
            (true, Some("tok"), Some("PIN_x-1"))
        );
        assert_eq!(a.ws_url(), "wss://203.0.113.7:8740/ws");
        assert_eq!(a.to_link(), "sppys://203.0.113.7:8740/tok#PIN_x-1");
        assert!(!a.unencrypted_over_internet());
        assert_eq!(parse_address("sppys://h/tok").unwrap().pin, None);
    }

    #[test]
    fn trailing_slash_means_no_token() {
        assert_eq!(parse_address("sppy://h:1/").unwrap().token, None);
    }

    #[test]
    fn unencrypted_links_over_the_internet_are_told_apart() {
        let clear = |link: &str| parse_address(link).unwrap().unencrypted_over_internet();
        for public in
            ["sppy://example.org/t", "sppy://203.0.113.7:8740/t", "sppy://[2001:db8::1]/t"]
        {
            assert!(clear(public), "{public}");
        }
        for private in [
            "sppy://localhost/t",
            "sppy://127.0.0.1/t",
            "sppy://[::1]/t",
            "sppy://192.168.1.20/t",
            "sppy://10.1.2.3/t",
            "sppy://172.20.0.5/t",
            "sppy://169.254.3.4/t",
            // Tailscale: its addresses and names travel inside WireGuard.
            "sppy://100.101.102.103/t",
            "sppy://[fd7a:115c:a1e0::1]/t",
            "sppy://box.tailnet-1234.ts.net/t",
            "sppy://[fe80::1]/t",
            "sppy://nas/t",
            "sppy://nas.local/t",
            "sppy://nas.lan/t",
            "sppy://nas.home.arpa/t",
            "sppys://example.org/t",
        ] {
            assert!(!clear(private), "{private}");
        }
    }

    #[test]
    fn reject_garbage() {
        for bad in [
            "",
            "sppy://",
            "http://h/t",
            "sppy://h:notaport/t",
            "sppy://h:70000/t",
            "a b",
            "sppy://[::1/t",
            "sppy://h/t/extra",
            // A pinned certificate means TLS.
            "sppy://h/t#PIN",
            "sppys://h/t#",
            "sppys://h#PIN",
        ] {
            assert!(parse_address(bad).is_err(), "{bad:?} should be rejected");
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
            invite_link(Some("box.ts.net:9000"), 8740, "tok", ip, None),
            "sppy://box.ts.net:9000/tok"
        );
    }

    #[test]
    fn public_address_without_port_uses_listen_port() {
        assert_eq!(
            invite_link(Some("box.ts.net"), 8741, "tok", None, None),
            "sppy://box.ts.net:8741/tok"
        );
        assert_eq!(invite_link(Some("  "), 8741, "tok", None, None), "sppy://127.0.0.1:8741/tok");
    }

    #[test]
    fn public_address_may_be_a_link() {
        assert_eq!(
            invite_link(Some("sppys://proxy.example.org"), 8740, "t", None, Some("PIN")),
            "sppys://proxy.example.org:8740/t"
        );
    }

    /// With the server's certificate pin, links are encrypted unless the public address
    /// says otherwise: `sppys://` for a proxy's real certificate, `sppy://` for none.
    #[test]
    fn links_carry_the_pin() {
        let ip = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)));
        assert_eq!(invite_link(None, 8740, "t", ip, Some("PIN")), "sppys://10.0.0.2:8740/t#PIN");
        assert_eq!(
            invite_link(Some("box.ts.net"), 8740, "t", ip, Some("PIN")),
            "sppys://box.ts.net:8740/t#PIN"
        );
        assert_eq!(
            invite_link(Some("sppy://box"), 8740, "t", ip, Some("PIN")),
            "sppy://box:8740/t"
        );
    }

    #[test]
    fn link_falls_back_to_ip() {
        let v4 = Some(IpAddr::V4(Ipv4Addr::new(100, 64, 1, 2)));
        assert_eq!(invite_link(None, 8740, "tok", v4, None), "sppy://100.64.1.2:8740/tok");
        let v6 = Some(IpAddr::V6(Ipv6Addr::new(0xfd7a, 0, 0, 0, 0, 0, 0, 1)));
        assert_eq!(invite_link(None, 8740, "tok", v6, None), "sppy://[fd7a::1]:8740/tok");
        assert_eq!(invite_link(None, 8740, "tok", None, None), "sppy://127.0.0.1:8740/tok");
    }
}

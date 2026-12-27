//! Server addresses and invite links (spec §7.3).
//!
//! `sppys://host[:port]/<token>[#<pin>]` → `wss://…/ws` + `https://…`; a bare
//! `host[:port]` is the same without a token. Links are always encrypted.

use std::net::{IpAddr, Ipv6Addr, UdpSocket};

use sppy_proto::DEFAULT_PORT;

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
}

pub fn parse_address(s: &str) -> Result<ServerAddress, LinkError> {
    parse(s).map(|(address, _)| address)
}

/// The address, and whether it names its port.
fn parse(s: &str) -> Result<(ServerAddress, bool), LinkError> {
    let err = || LinkError::Invalid(s.to_owned());
    let s = s.trim();
    if s.is_empty() || s.contains(char::is_whitespace) {
        return Err(err());
    }
    let rest = if let Some(r) = s.strip_prefix("sppys://") {
        r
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
            "" => None,
            t => Some(t.strip_prefix(':').ok_or_else(err)?.parse().map_err(|_| err())?),
        };
        (host.to_owned(), port)
    } else if authority.parse::<Ipv6Addr>().is_ok() {
        // Without brackets there is no telling a port from the last group: it is all address.
        (authority.to_owned(), None)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p.parse().map_err(|_| err())?)),
            None => (authority.to_owned(), None),
        }
    };
    // A pin is the server's TLS certificate, and it goes with the token it guards.
    if host.is_empty() || (pin.is_some() && token.is_none()) {
        return Err(err());
    }
    let named = port.is_some();
    Ok((ServerAddress { host, port: port.unwrap_or(DEFAULT_PORT), token, pin }, named))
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
/// last is a TLS proxy with a real certificate, so the link goes without the pin.
pub fn invite_link(
    public_address: Option<&str>,
    port: u16,
    token: &str,
    fallback_ip: Option<IpAddr>,
    pin: &str,
) -> String {
    let public = public_address.map(str::trim).filter(|s| !s.is_empty());
    let proxy = public.is_some_and(|p| p.starts_with("sppys://"));
    let mut addr = match public.and_then(|p| parse(p).ok()) {
        Some((address, true)) => address,
        Some((address, false)) => ServerAddress { port, ..address },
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
    fn addresses_are_parsed_and_written_back() {
        // Input; host, port, token, pin; the link and the WebSocket address made of them.
        for (input, host, port, token, pin, link, ws_url) in [
            (
                "sppys://box.ts.net:9000/abc",
                "box.ts.net",
                9000,
                Some("abc"),
                None,
                "sppys://box.ts.net:9000/abc",
                "wss://box.ts.net:9000/ws",
            ),
            (
                "sppys://h/tok",
                "h",
                8740,
                Some("tok"),
                None,
                "sppys://h:8740/tok",
                "wss://h:8740/ws",
            ),
            ("sppys://h:1/", "h", 1, None, None, "sppys://h:1", "wss://h:1/ws"),
            (
                "  10.0.0.5  ",
                "10.0.0.5",
                8740,
                None,
                None,
                "sppys://10.0.0.5:8740",
                "wss://10.0.0.5:8740/ws",
            ),
            (
                "myhost:1234",
                "myhost",
                1234,
                None,
                None,
                "sppys://myhost:1234",
                "wss://myhost:1234/ws",
            ),
            (
                "sppys://[fd7a::1]:8740/t",
                "fd7a::1",
                8740,
                Some("t"),
                None,
                "sppys://[fd7a::1]:8740/t",
                "wss://[fd7a::1]:8740/ws",
            ),
            // `#<pin>`: the server's own certificate, checked against the link instead of a
            // certificate authority.
            (
                "sppys://203.0.113.7:8740/tok#PIN_x-1",
                "203.0.113.7",
                8740,
                Some("tok"),
                Some("PIN_x-1"),
                "sppys://203.0.113.7:8740/tok#PIN_x-1",
                "wss://203.0.113.7:8740/ws",
            ),
        ] {
            let a = parse_address(input).unwrap();
            let expected = ServerAddress {
                host: host.into(),
                port,
                token: token.map(Into::into),
                pin: pin.map(Into::into),
            };
            assert_eq!(a, expected, "{input}");
            assert_eq!(a.to_link(), link, "{input}");
            assert_eq!(a.ws_url(), ws_url, "{input}");
        }
        assert_eq!(parse_address("box:9000").unwrap().http_base(), "https://box:9000");
    }

    #[test]
    fn reject_garbage() {
        for bad in [
            "",
            "sppys://",
            "http://h/t",
            "sppy://h/t",
            "sppys://h:notaport/t",
            "sppys://h:70000/t",
            "a b",
            "sppys://[::1/t",
            "sppys://h/t/extra",
            // More than one colon and no IPv6 address.
            "h:1:2",
            "2001:db8::xyz",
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
    fn invite_links_lead_to_the_public_address_or_this_machine() {
        let v4 = Some(IpAddr::V4(Ipv4Addr::new(100, 64, 1, 2)));
        let v6 = Some(IpAddr::V6(Ipv6Addr::new(0xfd7a, 0, 0, 0, 0, 0, 0, 1)));
        for (public_address, port, this_machine, expected) in [
            (Some("box.ts.net:9000"), 8740, v4, "sppys://box.ts.net:9000/tok#PIN"),
            (Some("box.ts.net"), 8741, None, "sppys://box.ts.net:8741/tok#PIN"),
            // Copied with a slash at the end.
            (Some("box.ts.net:9000/"), 8740, None, "sppys://box.ts.net:9000/tok#PIN"),
            (Some("sppys://proxy.example.org:443/"), 1, None, "sppys://proxy.example.org:443/tok"),
            // IPv6 without brackets is all address, its last group no port.
            (Some("2001:db8::5"), 8740, None, "sppys://[2001:db8::5]:8740/tok#PIN"),
            (Some("[2001:db8::5]"), 8741, None, "sppys://[2001:db8::5]:8741/tok#PIN"),
            (Some("[2001:db8::5]:9000"), 8740, None, "sppys://[2001:db8::5]:9000/tok#PIN"),
            // A proxy with a real certificate: no pin.
            (Some("sppys://proxy.example.org"), 8740, None, "sppys://proxy.example.org:8740/tok"),
            (Some("  "), 8741, None, "sppys://127.0.0.1:8741/tok#PIN"),
            (None, 8740, v4, "sppys://100.64.1.2:8740/tok#PIN"),
            (None, 8740, v6, "sppys://[fd7a::1]:8740/tok#PIN"),
            (None, 8740, None, "sppys://127.0.0.1:8740/tok#PIN"),
        ] {
            assert_eq!(
                invite_link(public_address, port, "tok", this_machine, "PIN"),
                expected,
                "{public_address:?}, {this_machine:?}"
            );
        }
    }
}

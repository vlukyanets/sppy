//! The server's own TLS. A self-signed certificate, made on the first start and kept in
//! the data directory, that invite links pin (`sppys://…/<token>#<pin>`): encrypted
//! without a domain, a certificate authority or a proxy. Every connection is encrypted:
//! a TLS proxy in front connects with TLS as well.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::server::TlsStream;

use crate::ServerError;
use crate::places::{Place, Places};

const CERT_FILE: &str = "tls-cert.der";
const KEY_FILE: &str = "tls-key.der";
/// A connection that sends nothing, or does not finish the handshake, is dropped.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub struct ServerTls {
    pub acceptor: tokio_rustls::TlsAcceptor,
    /// What links pin of the certificate ([`sppy_common::link::cert_pin`]).
    pub pin: String,
}

/// The certificate in `data_dir`, made on the first call. Never in place of one that is there
/// but cannot be used: every link given out pins it.
pub fn load_or_create(data_dir: &Path) -> Result<ServerTls, ServerError> {
    let cert = data_dir.join(CERT_FILE);
    // The certificate is saved last: a key alone is from a first start that was cut short.
    if std::fs::metadata(&cert).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        let (cert, key) = make(data_dir)?;
        return server_tls(cert, key);
    }
    let read = |path: &Path| {
        std::fs::read(path).map_err(|e| {
            ServerError::State(format!(
                "cannot read {}: {e}. The links given out need it: make it readable for the user \
                 the server runs as, or delete {} for a new certificate and give out new links",
                path.display(),
                cert.display()
            ))
        })
    };
    server_tls(read(&cert)?, read(&data_dir.join(KEY_FILE))?)
}

/// A new certificate and key in place of those in `data_dir`, for when the key may have
/// leaked: links pinning the old one no longer connect once the server uses the new one.
pub fn rotate(data_dir: &Path) -> Result<ServerTls, ServerError> {
    let (cert, key) = make(data_dir)?;
    server_tls(cert, key)
}

/// A new self-signed certificate and its key (DER), saved in `data_dir`.
fn make(data_dir: &Path) -> Result<(Vec<u8>, Vec<u8>), ServerError> {
    let made = rcgen::generate_simple_self_signed(vec!["sppy".to_owned()])
        .map_err(|e| ServerError::State(format!("cannot make a certificate: {e}")))?;
    let (cert, key) = (made.cert.der().to_vec(), made.signing_key.serialize_der());
    std::fs::create_dir_all(data_dir)?;
    sppy_common::file::replace_private_synced(&data_dir.join(KEY_FILE), &key)?;
    sppy_common::file::replace_private_synced(&data_dir.join(CERT_FILE), &cert)?;
    Ok((cert, key))
}

fn server_tls(cert: Vec<u8>, key: Vec<u8>) -> Result<ServerTls, ServerError> {
    let pin = sppy_common::link::cert_pin(&cert);
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let bad = |e: rustls::Error| ServerError::State(format!("unusable certificate: {e}"));
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(bad)?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)),
        )
        .map_err(bad)?;
    // WebSocket upgrades need HTTP/1.1.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(ServerTls { acceptor: tokio_rustls::TlsAcceptor::from(Arc::new(config)), pin })
}

/// A connection that holds its place while its socket is open.
pub struct Counted {
    io: TlsStream<TcpStream>,
    place: Place,
}

impl Counted {
    /// Its place, which its requests carry: a valid token there makes it a member's.
    pub fn place(&self) -> &Place {
        &self.place
    }
}

impl AsyncRead for Counted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for Counted {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }
}

/// Hands the HTTP server connections once their TLS handshake is done, which runs in its
/// own task so that a slow client holds up nobody. Each connection takes a newcomer's
/// place ([`Places`]): one from an address that has all it may is closed at once, and
/// a handshake that has to make way for a newer connection ends.
pub struct Listener {
    ready: mpsc::Receiver<(Counted, SocketAddr)>,
    local_addr: SocketAddr,
}

impl Listener {
    pub fn new(
        tcp: TcpListener,
        acceptor: tokio_rustls::TlsAcceptor,
        max_per_ip: usize,
    ) -> io::Result<Listener> {
        let local_addr = tcp.local_addr()?;
        let places = Places::new(max_per_ip);
        let (tx, ready) = mpsc::channel(64);
        tokio::spawn(async move {
            loop {
                let (stream, peer) = tokio::select! {
                    accepted = tcp.accept() => match accepted {
                        Ok(a) => a,
                        Err(e) => {
                            tracing::debug!("accept failed: {e}");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            continue;
                        }
                    },
                    // The HTTP server is gone: stop listening.
                    _ = tx.closed() => return,
                };
                let Some(place) = places.admit(peer.ip()) else {
                    tracing::debug!("too many connections (from {}); closing one", peer.ip());
                    continue;
                };
                let (tx, acceptor) = (tx.clone(), acceptor.clone());
                tokio::spawn(async move {
                    let handshake = tokio::time::timeout(HANDSHAKE_TIMEOUT, open(stream, acceptor));
                    let opened = tokio::select! {
                        opened = handshake => opened,
                        () = place.evicted() => {
                            tracing::debug!("connection from {peer} made way for a newer one");
                            return;
                        }
                    };
                    match opened {
                        Ok(Ok(io)) => {
                            let conn = Counted { io, place };
                            let _ = tx.send((conn, peer)).await;
                        }
                        Ok(Err(e)) => tracing::debug!("connection from {peer} dropped: {e}"),
                        Err(_) => tracing::debug!("connection from {peer} timed out"),
                    }
                });
            }
        });
        Ok(Listener { ready, local_addr })
    }
}

/// The connection ready for HTTP. Anything but a TLS handshake fails it.
async fn open(
    stream: TcpStream,
    acceptor: tokio_rustls::TlsAcceptor,
) -> io::Result<TlsStream<TcpStream>> {
    // Small control messages must not wait for Nagle's algorithm.
    if let Err(e) = stream.set_nodelay(true) {
        tracing::debug!("cannot set TCP_NODELAY: {e}");
    }
    acceptor.accept(stream).await
}

impl Listener {
    /// The next connection ready for HTTP.
    pub async fn accept(&mut self) -> (Counted, SocketAddr) {
        match self.ready.recv().await {
            Some(conn) => conn,
            // The accepting task never stops while this side lives.
            None => std::future::pending().await,
        }
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

/// The address that per-address limits count `ip` under. One IPv6 host usually holds a
/// whole /64 and can take any address in it, so an IPv6 address counts as its /64; an
/// IPv4 address written as IPv6 (`::ffff:a.b.c.d`) counts as that IPv4 address.
pub(crate) fn address_group(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(std::net::Ipv6Addr::from(v6.to_bits() & !u128::from(u64::MAX))),
        },
    }
}

#[cfg(test)]
mod address_tests {
    use super::*;

    fn group(s: &str) -> IpAddr {
        address_group(s.parse().unwrap())
    }

    #[test]
    fn an_ipv6_host_counts_as_its_slash_64() {
        assert_eq!(group("2001:db8:1:2::1"), group("2001:db8:1:2:ffff:ffff:ffff:ffff"));
        assert_ne!(group("2001:db8:1:2::1"), group("2001:db8:1:3::1"));
        assert_eq!(group("::ffff:203.0.113.5"), group("203.0.113.5"));
        assert_ne!(group("203.0.113.5"), group("203.0.113.6"));
        assert_eq!(group("::1"), group("::2"), "loopback is one /64 too");
    }
}

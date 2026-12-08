//! The server's own TLS. A self-signed certificate, made on the first start and kept in
//! the data directory, that invite links pin (`sppys://…/<token>#<pin>`): encrypted
//! without a domain, a certificate authority or a proxy. Every connection is encrypted:
//! a TLS proxy in front connects with TLS as well.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio_rustls::server::TlsStream;

use crate::ServerError;

const CERT_FILE: &str = "tls-cert.der";
const KEY_FILE: &str = "tls-key.der";
/// A connection that sends nothing, or does not finish the handshake, is dropped.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections open at once, whoever they are from: the server keeps file handles for
/// its own work, and an operating system gives a process only so many.
pub const MAX_CONNECTIONS: usize = 512;

pub struct ServerTls {
    pub acceptor: tokio_rustls::TlsAcceptor,
    /// What links pin of the certificate ([`sppy_common::link::cert_pin`]).
    pub pin: String,
}

/// The certificate in `data_dir`, made on the first call.
pub fn load_or_create(data_dir: &Path) -> Result<ServerTls, ServerError> {
    let (cert_path, key_path) = (data_dir.join(CERT_FILE), data_dir.join(KEY_FILE));
    let (cert, key) = match (std::fs::read(&cert_path), std::fs::read(&key_path)) {
        (Ok(cert), Ok(key)) => (cert, key),
        _ => make(data_dir)?,
    };
    server_tls(cert, key)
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
    crate::tokens::write_private_atomic(&data_dir.join(KEY_FILE), &key)?;
    crate::tokens::write_private_atomic(&data_dir.join(CERT_FILE), &cert)?;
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

/// How many connections are open, in all and per address; a connection counts until its
/// socket closes (also after a WebSocket upgrade).
struct Counts {
    total: Arc<Semaphore>,
    per_ip: Mutex<HashMap<IpAddr, usize>>,
    /// 0 = no limit per address.
    max_per_ip: usize,
}

impl Counts {
    /// A place for one more connection from `ip`, if there is one.
    fn admit(self: &Arc<Self>, ip: IpAddr) -> Option<Place> {
        let permit = self.total.clone().try_acquire_owned().ok()?;
        let ip = address_group(ip);
        let mut per_ip = self.per_ip.lock().expect("connection counts");
        let n = per_ip.entry(ip).or_default();
        if self.max_per_ip > 0 && *n >= self.max_per_ip {
            return None;
        }
        *n += 1;
        Some(Place { counts: self.clone(), ip, _permit: permit })
    }
}

/// One connection's place in [`Counts`], given back when it is dropped.
struct Place {
    counts: Arc<Counts>,
    ip: IpAddr,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut per_ip = self.counts.per_ip.lock().expect("connection counts");
        if let Some(n) = per_ip.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                per_ip.remove(&self.ip);
            }
        }
    }
}

/// A connection that holds its place while its socket is open.
pub struct Counted {
    io: TlsStream<TcpStream>,
    _place: Place,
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

/// Hands the HTTP server connections once their TLS handshake is done, which runs in its own task so that a slow client holds up nobody. Beyond
/// [`MAX_CONNECTIONS`], or `max_per_ip` from one address, new connections are closed
/// at once.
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
        let counts = Arc::new(Counts {
            total: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            per_ip: Mutex::default(),
            max_per_ip,
        });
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
                let Some(place) = counts.admit(peer.ip()) else {
                    tracing::debug!("too many connections (from {}); closing one", peer.ip());
                    continue;
                };
                let (tx, acceptor) = (tx.clone(), acceptor.clone());
                tokio::spawn(async move {
                    match tokio::time::timeout(HANDSHAKE_TIMEOUT, open(stream, acceptor)).await {
                        Ok(Ok(io)) => {
                            let conn = Counted { io, _place: place };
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

    /// Changing the address within a /64 gets no more connections than staying on one.
    #[test]
    fn the_per_address_limit_holds_across_a_slash_64() {
        let counts = Arc::new(Counts {
            total: Arc::new(Semaphore::new(100)),
            per_ip: Mutex::default(),
            max_per_ip: 4,
        });
        let places: Vec<_> = (1..=4)
            .map(|i| counts.admit(format!("2001:db8::{i}").parse().unwrap()).expect("room"))
            .collect();
        assert!(counts.admit("2001:db8::99".parse().unwrap()).is_none());
        assert!(counts.admit("2001:db8:0:1::1".parse().unwrap()).is_some(), "another /64");
        drop(places);
        assert!(counts.per_ip.lock().unwrap().len() <= 1, "counts are given back");
    }
}

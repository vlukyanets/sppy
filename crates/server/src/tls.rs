//! The server's own TLS. A self-signed certificate, made on the first start and kept in
//! the data directory, that invite links pin (`sppys://…/<token>#<pin>`): encrypted
//! without a domain, a certificate authority or a proxy. Plain connections share the
//! port (LAN links, a TLS proxy in front): the first byte tells them apart.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use crate::ServerError;

const CERT_FILE: &str = "tls-cert.der";
const KEY_FILE: &str = "tls-key.der";
/// A TLS record starts with this byte (handshake); HTTP starts with a letter.
const TLS_HANDSHAKE: u8 = 0x16;
/// A connection that sends nothing, or does not finish the handshake, is dropped.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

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
        _ => {
            let made = rcgen::generate_simple_self_signed(vec!["sppy".to_owned()])
                .map_err(|e| ServerError::State(format!("cannot make a certificate: {e}")))?;
            let (cert, key) = (made.cert.der().to_vec(), made.signing_key.serialize_der());
            std::fs::create_dir_all(data_dir)?;
            crate::tokens::write_private_atomic(&key_path, &key)?;
            crate::tokens::write_private_atomic(&cert_path, &cert)?;
            (cert, key)
        }
    };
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

/// A plain or a TLS connection, as the HTTP server sees it.
pub trait Conn: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Conn for T {}

/// Hands the HTTP server connections that are ready: TLS ones after their handshake,
/// which runs in its own task so that a slow client holds up nobody.
pub struct Listener {
    ready: mpsc::Receiver<(Box<dyn Conn>, SocketAddr)>,
    local_addr: SocketAddr,
}

impl Listener {
    pub fn new(tcp: TcpListener, acceptor: tokio_rustls::TlsAcceptor) -> io::Result<Listener> {
        let local_addr = tcp.local_addr()?;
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
                let (tx, acceptor) = (tx.clone(), acceptor.clone());
                tokio::spawn(async move {
                    match tokio::time::timeout(HANDSHAKE_TIMEOUT, open(stream, acceptor)).await {
                        Ok(Ok(conn)) => {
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

async fn open(stream: TcpStream, acceptor: tokio_rustls::TlsAcceptor) -> io::Result<Box<dyn Conn>> {
    // Small control messages must not wait for Nagle's algorithm.
    if let Err(e) = stream.set_nodelay(true) {
        tracing::debug!("cannot set TCP_NODELAY: {e}");
    }
    let mut first = [0u8; 1];
    if stream.peek(&mut first).await? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if first[0] == TLS_HANDSHAKE {
        Ok(Box::new(acceptor.accept(stream).await?))
    } else {
        Ok(Box::new(stream))
    }
}

impl axum::serve::Listener for Listener {
    type Io = Box<dyn Conn>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.ready.recv().await {
            Some(conn) => conn,
            // The accepting task never stops while this side lives.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local_addr)
    }
}

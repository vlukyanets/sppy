//! The server's own TLS: a self-signed certificate that invite links pin, on the same
//! port as plain connections (LAN links, a TLS proxy in front).

mod common;

use std::sync::Arc;

use common::*;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sppy_proto::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Takes any certificate: the test compares it with the pin itself.
#[derive(Debug)]
struct AnyCert;

impl ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The pin of the certificate the server shows, and its answer to a plain HTTP request
/// over that TLS connection.
async fn over_tls(addr: std::net::SocketAddr) -> (String, String) {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .dangerous()
    .with_custom_certificate_verifier(Arc::new(AnyCert))
    .with_no_client_auth();
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let name = ServerName::IpAddress(addr.ip().into());
    let mut tls =
        tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, tcp).await.unwrap();
    let cert = tls.get_ref().1.peer_certificates().unwrap()[0].clone();
    tls.write_all(b"GET /media/x HTTP/1.1\r\nHost: s\r\nConnection: close\r\n\r\n").await.unwrap();
    let mut answer = String::new();
    tls.read_to_string(&mut answer).await.unwrap();
    (sppy_common::link::cert_pin(&cert), answer)
}

#[tokio::test]
async fn tls_and_plain_share_the_port_and_the_pin_stays() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let pin = server.cert_pin.clone();
    assert_eq!(pin.len(), 43, "{pin}");

    let (shown, answer) = over_tls(server.local_addr).await;
    assert_eq!(shown, pin, "the certificate is the one the links pin");
    assert!(answer.starts_with("HTTP/1.1 "), "{answer}");

    // Plain WebSocket on the same port.
    let (_c, welcome) = TestClient::hello(
        server.local_addr,
        Auth::Invite { token: server.invite_token() },
        "plain",
    )
    .await;
    assert!(matches!(welcome, ServerMsg::Welcome(_)), "{welcome:?}");
    server.shutdown().await;

    let again = start_server(dir.path(), test_config()).await;
    assert_eq!(again.cert_pin, pin, "kept across restarts: links stay valid");
    again.shutdown().await;
}

/// With unencrypted connections off, a plain one is refused with a reason the app can
/// tell (403 and a header), not dropped like a broken network; encrypted ones work.
#[tokio::test]
async fn plain_connections_can_be_refused() {
    let dir = tempfile::tempdir().unwrap();
    let config = sppy_server::ServerConfig { allow_unencrypted: false, ..test_config() };
    let server = start_server(dir.path(), config).await;
    let refused = tokio_tungstenite::connect_async(format!("ws://{}/ws", server.local_addr)).await;
    let Err(tokio_tungstenite::tungstenite::Error::Http(response)) = refused else {
        panic!("expected an HTTP refusal, got {refused:?}");
    };
    assert_eq!(response.status(), 403);
    assert!(response.headers().contains_key(sppy_common::link::ENCRYPTION_REQUIRED_HEADER));

    let mut plain = tokio::net::TcpStream::connect(server.local_addr).await.unwrap();
    plain
        .write_all(b"GET /media/x?t=y HTTP/1.1\r\nHost: s\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut answer = String::new();
    plain.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 403"), "media too: {answer}");

    let (_, answer) = over_tls(server.local_addr).await;
    assert!(answer.starts_with("HTTP/1.1 401"), "encrypted: on to the token check: {answer}");
    server.shutdown().await;
}

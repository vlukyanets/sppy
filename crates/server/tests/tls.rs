//! The server's own TLS: a self-signed certificate that invite links pin. It is the only
//! way in: a TLS proxy in front connects with TLS as well.

mod common;

use common::*;
use sppy_proto::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The pin of the certificate the server shows, and its answer to a plain HTTP request
/// over that TLS connection.
async fn over_tls(addr: std::net::SocketAddr) -> (String, String) {
    let mut tls = tls(tokio::net::TcpStream::connect(addr).await.unwrap()).await;
    let cert = tls.get_ref().1.peer_certificates().unwrap()[0].clone();
    tls.write_all(b"GET /media/x HTTP/1.1\r\nHost: s\r\nConnection: close\r\n\r\n").await.unwrap();
    let mut answer = String::new();
    tls.read_to_string(&mut answer).await.unwrap();
    (sppy_common::link::cert_pin(&cert), answer)
}

#[tokio::test]
async fn the_certificate_is_the_pinned_one_and_stays() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let pin = server.cert_pin.clone();
    assert_eq!(pin.len(), 43, "{pin}");

    let (shown, answer) = over_tls(server.local_addr).await;
    assert_eq!(shown, pin, "the certificate is the one the links pin");
    assert!(answer.starts_with("HTTP/1.1 401"), "on to the token check: {answer}");
    server.shutdown().await;

    let again = start_server(dir.path(), test_config()).await;
    assert_eq!(again.cert_pin, pin, "kept across restarts: links stay valid");
    again.shutdown().await;
}

/// Without TLS nothing is served, not even a refusal: plain HTTP gets the connection
/// closed, and a WebSocket over plain TCP fails.
#[tokio::test]
async fn plain_connections_get_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_server(dir.path(), test_config()).await;
    let mut plain = tokio::net::TcpStream::connect(server.local_addr).await.unwrap();
    plain
        .write_all(b"GET /media/x?t=y HTTP/1.1\r\nHost: s\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut answer = Vec::new();
    let read = tokio::time::timeout(TIMEOUT, plain.read_to_end(&mut answer)).await;
    assert!(read.is_ok(), "the connection is closed, not left hanging");
    assert!(!answer.starts_with(b"HTTP"), "{}", String::from_utf8_lossy(&answer));

    let tcp = tokio::net::TcpStream::connect(server.local_addr).await.unwrap();
    let ws = tokio_tungstenite::client_async(format!("ws://{}/ws", server.local_addr), tcp).await;
    assert!(ws.is_err(), "a plain WebSocket gets in");

    let (_c, welcome) =
        TestClient::hello(server.local_addr, Auth::Invite { token: server.invite_token() }, "g")
            .await;
    assert!(matches!(welcome, ServerMsg::Welcome(_)), "encrypted ones still do: {welcome:?}");
    server.shutdown().await;
}

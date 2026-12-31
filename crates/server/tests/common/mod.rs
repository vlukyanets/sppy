#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sppy_proto::*;
use sppy_server::{ServerConfig, ServerHandle};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

pub const TIMEOUT: Duration = Duration::from_secs(2);

pub fn test_config() -> ServerConfig {
    ServerConfig { listen: "127.0.0.1:0".parse().unwrap(), ..ServerConfig::default() }
}

pub async fn start_server(dir: &Path, config: ServerConfig) -> ServerHandle {
    sppy_server::start(config, dir.to_path_buf()).await.expect("server starts")
}

/// Takes any certificate: the server only speaks TLS, and tests that care about which
/// certificate compare its pin themselves.
#[derive(Debug)]
pub struct AnyCert;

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

pub fn tls_config() -> Arc<rustls::ClientConfig> {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .dangerous()
    .with_custom_certificate_verifier(Arc::new(AnyCert))
    .with_no_client_auth();
    Arc::new(config)
}

/// A TLS connection to the server over `tcp`.
pub async fn tls(tcp: TcpStream) -> TlsStream<TcpStream> {
    let name = ServerName::IpAddress(tcp.peer_addr().unwrap().ip().into());
    tokio_rustls::TlsConnector::from(tls_config()).connect(name, tcp).await.unwrap()
}

/// A TCP connection to `addr` from `127.0.0.<n>`, as a second machine would make.
pub async fn tcp_from(addr: SocketAddr, n: u8) -> TcpStream {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind(SocketAddr::from(([127, 0, 0, n], 0))).unwrap();
    socket.connect(addr).await.unwrap()
}

/// An HTTPS client for the server's own certificate.
pub fn https() -> reqwest::Client {
    reqwest::Client::builder().tls_danger_accept_invalid_certs(true).build().unwrap()
}

/// A WebSocket handshake over `tcp`.
pub async fn ws_over(
    addr: SocketAddr,
    tcp: TcpStream,
) -> Result<
    (
        WebSocketStream<MaybeTlsStream<TcpStream>>,
        tokio_tungstenite::tungstenite::handshake::client::Response,
    ),
    tokio_tungstenite::tungstenite::Error,
> {
    let connector = Some(Connector::Rustls(tls_config()));
    tokio_tungstenite::client_async_tls_with_config(
        format!("wss://{addr}/ws"),
        tcp,
        None,
        connector,
    )
    .await
}

pub struct TestClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_req: u32,
    addr: SocketAddr,
    session_token: String,
}

impl TestClient {
    pub async fn connect_raw(addr: SocketAddr) -> TestClient {
        let (ws, _) = ws_over(addr, TcpStream::connect(addr).await.unwrap()).await.unwrap();
        TestClient { ws, next_req: 1, addr, session_token: String::new() }
    }

    /// [`Self::connect_raw`] from another local address (`127.0.0.<n>`), as a second
    /// machine would.
    pub async fn connect_raw_from(addr: SocketAddr, n: u8) -> TestClient {
        let (ws, _) = ws_over(addr, tcp_from(addr, n).await).await.unwrap();
        TestClient { ws, next_req: 1, addr, session_token: String::new() }
    }

    /// A WebSocket handshake from `127.0.0.<n>`: the HTTP status the server answers with.
    pub async fn handshake_status_from(addr: SocketAddr, n: u8) -> u16 {
        match ws_over(addr, tcp_from(addr, n).await).await {
            Ok((_, response)) => response.status().as_u16(),
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                response.status().as_u16()
            }
            Err(e) => panic!("handshake failed: {e}"),
        }
    }

    pub async fn hello(addr: SocketAddr, auth: Auth, nickname: &str) -> (TestClient, ServerMsg) {
        let mut c = Self::connect_raw(addr).await;
        c.send(ClientMsg::Hello { protocol: PROTOCOL_VERSION, auth, nickname: nickname.into() })
            .await;
        let first = c.recv().await;
        (c, first)
    }

    /// Connect and expect a Welcome.
    pub async fn join(addr: SocketAddr, auth: Auth, nickname: &str) -> (TestClient, Welcome) {
        let (mut c, first) = Self::hello(addr, auth, nickname).await;
        match first {
            ServerMsg::Welcome(w) => {
                c.session_token = w.session_token.clone();
                (c, w)
            }
            other => panic!("expected Welcome, got {other:?}"),
        }
    }

    pub fn req(&mut self) -> u32 {
        self.next_req += 1;
        self.next_req
    }

    pub async fn send(&mut self, msg: ClientMsg) {
        self.ws.send(Message::text(encode(&msg))).await.unwrap();
    }

    /// Send; false when the server has already closed the connection.
    pub async fn try_send(&mut self, msg: ClientMsg) -> bool {
        self.ws.send(Message::text(encode(&msg))).await.is_ok()
    }

    pub async fn send_raw(&mut self, text: &str) {
        self.ws.send(Message::text(text.to_owned())).await.unwrap();
    }

    /// Send text as is; false when the server closed the connection before taking it all.
    pub async fn try_send_raw(&mut self, text: &str) -> bool {
        self.ws.send(Message::text(text.to_owned())).await.is_ok()
    }

    /// Next server message; panics after [`TIMEOUT`] or when the socket closes.
    pub async fn recv(&mut self) -> ServerMsg {
        self.try_recv().await.expect("socket closed while waiting for a message")
    }

    /// Next server message, or None when the socket is closed.
    pub async fn try_recv(&mut self) -> Option<ServerMsg> {
        loop {
            let frame = tokio::time::timeout(TIMEOUT, self.ws.next()).await.expect("timed out");
            match frame {
                Some(Ok(Message::Text(t))) => return Some(decode_server(t.as_str()).unwrap()),
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return None,
                Some(Ok(_)) => continue,
            }
        }
    }

    pub async fn recv_until(&mut self, pred: impl Fn(&ServerMsg) -> bool) -> ServerMsg {
        loop {
            let m = self.recv().await;
            if pred(&m) {
                return m;
            }
        }
    }

    /// The library once it is one that `pred` takes: fetched whenever the server tells of it.
    pub async fn library_until(
        &mut self,
        pred: impl Fn(&[LibraryNode]) -> bool,
    ) -> Vec<LibraryNode> {
        loop {
            self.recv_until(|m| matches!(m, ServerMsg::Library { .. })).await;
            let roots = self.fetch_library().await.roots;
            if pred(&roots) {
                return roots;
            }
        }
    }

    pub async fn fetch_library(&self) -> LibraryList {
        let url = format!("https://{}/library", self.addr);
        let answer = https().get(url).bearer_auth(&self.session_token).send().await.unwrap();
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.headers()["content-encoding"], "deflate");
        let packed = answer.bytes().await.unwrap();
        let json = miniz_oxide::inflate::decompress_to_vec_zlib(&packed).unwrap();
        serde_json::from_slice(&json).unwrap()
    }

    /// Drain messages until the socket closes; returns everything received.
    pub async fn recv_until_closed(&mut self) -> Vec<ServerMsg> {
        let mut out = Vec::new();
        while let Some(m) = self.try_recv().await {
            out.push(m);
        }
        out
    }
}

/// A client that keeps itself alive in the background: it pings every 200 ms and takes
/// every frame off the socket as it arrives. However long the test spends on a message
/// (a playlist of megabytes in a debug build on a slow machine), the server never sees it
/// as silent or as not reading.
pub struct LiveClient {
    out: tokio::sync::mpsc::UnboundedSender<ClientMsg>,
    inbox: tokio::sync::mpsc::UnboundedReceiver<String>,
    tasks: [tokio::task::JoinHandle<()>; 2],
}

impl TestClient {
    pub fn keep_alive(self) -> LiveClient {
        let (mut sink, mut stream) = self.ws.split();
        let (out, mut outgoing) = tokio::sync::mpsc::unbounded_channel::<ClientMsg>();
        let (to_inbox, inbox) = tokio::sync::mpsc::unbounded_channel();
        let writer = tokio::spawn(async move {
            let mut ping = tokio::time::interval(Duration::from_millis(200));
            loop {
                let msg = tokio::select! {
                    msg = outgoing.recv() => match msg {
                        Some(msg) => msg,
                        None => return,
                    },
                    _ = ping.tick() => ClientMsg::ping(0),
                };
                if sink.send(Message::text(encode(&msg))).await.is_err() {
                    return;
                }
            }
        });
        // Only taken off the socket here; decoding is left to whoever reads the inbox.
        let reader = tokio::spawn(async move {
            while let Some(Ok(frame)) = stream.next().await {
                match frame {
                    Message::Text(t) => {
                        if to_inbox.send(t.as_str().to_owned()).is_err() {
                            return;
                        }
                    }
                    Message::Close(_) => return,
                    _ => {}
                }
            }
        });
        LiveClient { out, inbox, tasks: [writer, reader] }
    }
}

impl LiveClient {
    pub fn send(&self, msg: ClientMsg) {
        self.out.send(msg).expect("the writer runs until the client is dropped");
    }

    /// Next server message; panics after [`TIMEOUT`] or when the socket closes.
    pub async fn recv(&mut self) -> ServerMsg {
        let text = tokio::time::timeout(TIMEOUT, self.inbox.recv())
            .await
            .expect("timed out")
            .expect("socket closed while waiting for a message");
        decode_server(&text).unwrap()
    }

    pub async fn recv_until(&mut self, pred: impl Fn(&ServerMsg) -> bool) -> ServerMsg {
        loop {
            let m = self.recv().await;
            if pred(&m) {
                return m;
            }
        }
    }
}

impl Drop for LiveClient {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// What a client says of its player in this run; not ready.
#[allow(dead_code)]
pub fn report(run: RunId, player: PlayerReport) -> ClientMsg {
    ClientMsg::Report(Report { run, player, ready: false, title: None, duration_ms: None })
}

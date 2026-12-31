//! Reaching the server the way an attacker would: raw TCP, TLS that takes any certificate
//! (it is our own server; the pin is not the point here), WebSocket, joining a room.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sppy_common::link::ServerAddress;
use sppy_proto::{
    Auth, ClientMsg, FileId, LibraryList, LibraryNode, PROTOCOL_VERSION, ServerMsg, Welcome,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A byte stream to the server, encrypted or not as the link says.
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// How long to wait for any one answer.
pub const ANSWER: Duration = Duration::from_secs(5);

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

fn tls_config() -> Arc<rustls::ClientConfig> {
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("default protocol versions")
    .dangerous()
    .with_custom_certificate_verifier(Arc::new(AnyCert))
    .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
}

/// The server an invite link (or host link) points at.
#[derive(Clone)]
pub struct Target {
    pub addr: ServerAddress,
    /// Over TLS, as every link is; off only for [`Target::plain`].
    pub secure: bool,
    /// The token in the link given with `--link`.
    pub token: String,
    /// The session tokens every Welcome gave: an attack's connections that the server cut
    /// keep their places a while, which [`Target::free_places`] gives back.
    joined: Arc<Mutex<Vec<String>>>,
}

impl Target {
    pub fn parse(link: &str) -> Result<Target> {
        let addr = sppy_common::link::parse_address(link).map_err(|e| anyhow!("{link}: {e}"))?;
        let token = addr.token.clone().ok_or_else(|| anyhow!("the link has no token"))?;
        Ok(Target { addr, secure: true, token, joined: Arc::default() })
    }

    pub fn host_port(&self) -> String {
        format!("{}:{}", self.addr.host, self.addr.port)
    }

    /// The same server without TLS, which it must refuse.
    pub fn plain(&self) -> Target {
        let mut t = self.clone();
        t.secure = false;
        t.addr.pin = None;
        t
    }

    pub async fn tcp(&self) -> Result<TcpStream> {
        TcpStream::connect(self.host_port()).await.with_context(|| self.host_port())
    }

    /// TCP, with TLS on top when the link is encrypted.
    pub async fn stream(&self) -> Result<Box<dyn Stream>> {
        let tcp = self.tcp().await?;
        if !self.secure {
            return Ok(Box::new(tcp));
        }
        let name = ServerName::try_from(self.addr.host.clone())
            .unwrap_or_else(|_| ServerName::try_from("sppy").expect("a valid name"));
        let tls = tokio_rustls::TlsConnector::from(tls_config()).connect(name, tcp).await?;
        Ok(Box::new(tls))
    }

    /// The WebSocket handshake only.
    pub async fn ws(&self) -> Result<Ws, tokio_tungstenite::tungstenite::Error> {
        let connector = self.secure.then(|| tokio_tungstenite::Connector::Rustls(tls_config()));
        let url = match self.secure {
            true => self.addr.ws_url(),
            false => format!("ws://{}/ws", self.host_port()),
        };
        let (ws, _) =
            tokio_tungstenite::connect_async_tls_with_config(url, None, false, connector).await?;
        Ok(ws)
    }

    /// Hello with `auth`, and the first answer.
    pub async fn hello(&self, auth: Auth, nickname: &str) -> Result<(Ws, ServerMsg)> {
        let answer = self.hello_unrecorded(auth, nickname).await?;
        // A comeback gets a new token: the place is freed with that one.
        if let (_, ServerMsg::Welcome(w)) = &answer {
            self.joined.lock().expect("joined").push(w.session_token.clone());
        }
        Ok(answer)
    }

    async fn hello_unrecorded(&self, auth: Auth, nickname: &str) -> Result<(Ws, ServerMsg)> {
        let mut ws = self.ws().await?;
        send(&mut ws, &hello(auth, nickname)).await?;
        let first = recv(&mut ws).await?.ok_or_else(|| anyhow!("closed without an answer"))?;
        Ok((ws, first))
    }

    /// Join with the link's token.
    pub async fn join(&self, nickname: &str) -> Result<(Ws, Welcome)> {
        let auth = Auth::Invite { token: self.token.clone() };
        match self.hello(auth, nickname).await? {
            (ws, ServerMsg::Welcome(w)) => Ok((ws, w)),
            (_, other) => bail!("not let in: {other:?}"),
        }
    }

    /// Come back with each session token a Welcome gave and leave for good, so that the next
    /// attack finds the room as empty as the last one did. A session that has left already,
    /// or a token used since, is refused, which is fine.
    pub async fn free_places(&self) {
        let sessions = std::mem::take(&mut *self.joined.lock().expect("joined"));
        for session_token in sessions {
            if let Ok((ws, ServerMsg::Welcome(_))) =
                self.hello_unrecorded(Auth::Resume { session_token }, "x").await
            {
                leave(ws).await;
            }
        }
    }

    /// A plain HTTP GET; the status line of the answer (empty if none came).
    pub async fn get(&self, path_and_headers: &str) -> Result<String> {
        let mut s = self.stream().await?;
        let request = format!(
            "GET {path_and_headers}\r\nHost: {}\r\nConnection: close\r\n\r\n",
            self.addr.host
        );
        s.write_all(request.as_bytes()).await?;
        let mut buf = vec![0u8; 256];
        let n = tokio::time::timeout(ANSWER, s.read(&mut buf)).await.unwrap_or(Ok(0)).unwrap_or(0);
        let text = String::from_utf8_lossy(&buf[..n]).into_owned();
        Ok(text.lines().next().unwrap_or_default().to_owned())
    }

    /// The first file of the server's library.
    pub async fn library_file(&self, token: &str) -> Result<Option<FileId>> {
        fn first(nodes: &[LibraryNode]) -> Option<FileId> {
            nodes.iter().find_map(|n| match n {
                LibraryNode::File { file_id, .. } => Some(file_id.clone()),
                LibraryNode::Dir { children, .. } => first(children),
            })
        }
        let mut s = self.stream().await?;
        // HTTP/1.0: the answer comes in one piece, up to the end of the connection.
        let request = format!("GET /library HTTP/1.0\r\nAuthorization: Bearer {token}\r\n\r\n");
        s.write_all(request.as_bytes()).await?;
        let mut answer = Vec::new();
        tokio::time::timeout(ANSWER, s.read_to_end(&mut answer)).await??;
        let body = answer.windows(4).position(|w| w == b"\r\n\r\n").map(|at| &answer[at + 4..]);
        let json = body
            .and_then(|b| miniz_oxide::inflate::decompress_to_vec_zlib(b).ok())
            .ok_or_else(|| {
                let status = String::from_utf8_lossy(&answer);
                anyhow!("no library came: {}", status.lines().next().unwrap_or("no answer"))
            })?;
        Ok(first(&serde_json::from_slice::<LibraryList>(&json)?.roots))
    }
}

pub fn hello(auth: Auth, nickname: &str) -> ClientMsg {
    ClientMsg::Hello { protocol: PROTOCOL_VERSION, auth, nickname: nickname.into() }
}

pub async fn send(ws: &mut Ws, msg: &ClientMsg) -> Result<()> {
    ws.send(Message::text(sppy_proto::encode(msg))).await?;
    Ok(())
}

pub async fn send_raw(ws: &mut Ws, text: String) -> Result<()> {
    ws.send(Message::text(text)).await?;
    Ok(())
}

/// The next server message; `None` once the connection is closed (or nothing came in time).
pub async fn recv(ws: &mut Ws) -> Result<Option<ServerMsg>> {
    loop {
        let frame = match tokio::time::timeout(ANSWER, ws.next()).await {
            Ok(f) => f,
            Err(_) => return Ok(None),
        };
        match frame {
            Some(Ok(Message::Text(t))) => return Ok(sppy_proto::decode_server(t.as_str()).ok()),
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return Ok(None),
            Some(Ok(_)) => continue,
        }
    }
}

/// Read until the server closes the connection or goes quiet; what it sent.
pub async fn drain(ws: &mut Ws) -> Vec<ServerMsg> {
    let mut out = Vec::new();
    while let Ok(Some(m)) = recv(ws).await {
        out.push(m);
    }
    out
}

/// Leave the room for good (Bye): otherwise the server keeps the place a minute for a
/// comeback, and a few attacks in a row fill the room.
pub async fn leave(mut ws: Ws) {
    let _ = send(&mut ws, &ClientMsg::Bye).await;
    let _ = ws.close(None).await;
}

/// Whether the connection is still open after `wait` (it answers a ping).
pub async fn still_open(ws: &mut Ws) -> bool {
    if send(ws, &ClientMsg::ping(1)).await.is_err() {
        return false;
    }
    loop {
        match recv(ws).await {
            Ok(Some(ServerMsg::Pong { .. })) => return true,
            Ok(Some(_)) => continue,
            _ => return false,
        }
    }
}

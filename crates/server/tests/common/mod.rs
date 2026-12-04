#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use sppy_proto::*;
use sppy_server::{ServerConfig, ServerHandle};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub const TIMEOUT: Duration = Duration::from_secs(2);

pub fn test_config() -> ServerConfig {
    ServerConfig { listen: "127.0.0.1:0".parse().unwrap(), ..ServerConfig::default() }
}

pub async fn start_server(dir: &Path, config: ServerConfig) -> ServerHandle {
    sppy_server::start(config, dir.to_path_buf()).await.expect("server starts")
}

pub struct TestClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_req: u32,
}

impl TestClient {
    pub async fn connect_raw(addr: SocketAddr) -> TestClient {
        let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        TestClient { ws, next_req: 1 }
    }

    /// [`Self::connect_raw`] from another local address (`127.0.0.<n>`), as a second
    /// machine would.
    pub async fn connect_raw_from(addr: SocketAddr, n: u8) -> TestClient {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind(SocketAddr::from(([127, 0, 0, n], 0))).unwrap();
        let tcp = socket.connect(addr).await.unwrap();
        let (ws, _) =
            tokio_tungstenite::client_async(format!("ws://{addr}/ws"), MaybeTlsStream::Plain(tcp))
                .await
                .unwrap();
        TestClient { ws, next_req: 1 }
    }

    /// A WebSocket handshake from `127.0.0.<n>`: the HTTP status the server answers with.
    pub async fn handshake_status_from(addr: SocketAddr, n: u8) -> u16 {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind(SocketAddr::from(([127, 0, 0, n], 0))).unwrap();
        let tcp = socket.connect(addr).await.unwrap();
        match tokio_tungstenite::client_async(format!("ws://{addr}/ws"), tcp).await {
            Ok((_, response)) => response.status().as_u16(),
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                response.status().as_u16()
            }
            Err(e) => panic!("handshake failed: {e}"),
        }
    }

    pub async fn hello(addr: SocketAddr, auth: Auth, nickname: &str) -> (TestClient, ServerMsg) {
        let mut c = Self::connect_raw(addr).await;
        c.send(ClientMsg::Hello {
            protocol: PROTOCOL_VERSION,
            room: RoomId::main(),
            auth,
            nickname: nickname.into(),
            client: "test/0".into(),
        })
        .await;
        let first = c.recv().await;
        (c, first)
    }

    /// Connect and expect a Welcome.
    pub async fn join(addr: SocketAddr, auth: Auth, nickname: &str) -> (TestClient, Welcome) {
        let (c, first) = Self::hello(addr, auth, nickname).await;
        match first {
            ServerMsg::Welcome(w) => (c, w),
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
                    _ = ping.tick() => ClientMsg::Ping { client_time_ms: 0 },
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

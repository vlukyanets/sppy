//! Serving HTTP/1.1 on the connections the listener hands over. `axum::serve` cannot
//! limit how long a request's headers may take: without that, a connection that sends
//! half a request and stops holds its place for ever.

use std::time::Duration;

use axum::Router;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;

use crate::tls::Listener;

/// Whose requests a connection carries, as the last of them showed: it ends when they leave
/// the room. Ending only what is sent to them is not enough, as whoever reads nothing takes
/// no end of it either, and would keep the connection and the file.
#[derive(Clone, Default)]
pub struct Holder(watch::Sender<Option<watch::Receiver<()>>>);

impl Holder {
    /// `present` closes when the participant is no longer in the room.
    pub fn set(&self, present: watch::Receiver<()>) {
        self.0.send_replace(Some(present));
    }

    /// Returns once the participant has left.
    async fn left(&self) {
        let mut holder = self.0.subscribe();
        loop {
            let present = holder.borrow_and_update().clone();
            let left = async {
                match present {
                    // Nothing is ever sent on it.
                    Some(mut present) => while present.changed().await.is_ok() {},
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = left => return,
                _ = holder.changed() => {}
            }
        }
    }
}

/// Serve until `stop` fires; then every connection finishes its current request and
/// closes (WebSockets end with the hub). The caller bounds how long that may take.
pub async fn serve(
    mut listener: Listener,
    app: Router,
    header_timeout: Duration,
    mut stop: oneshot::Receiver<()>,
) {
    let (stopping_tx, stopping) = watch::channel(false);
    let mut conns = JoinSet::new();
    loop {
        tokio::select! {
            (io, peer) = listener.accept() => {
                let place = io.place().clone();
                // Handlers may ask where a request comes from (`ConnectInfo`), and promote
                // the connection once it shows a token (`Place`).
                let for_requests = place.clone();
                let holder = Holder::default();
                let held_by = holder.clone();
                let service = TowerToHyperService::new(tower::ServiceExt::map_request(
                    app.clone(),
                    move |mut req: axum::http::Request<hyper::body::Incoming>| {
                        req.extensions_mut().insert(axum::extract::ConnectInfo(peer));
                        req.extensions_mut().insert(for_requests.clone());
                        req.extensions_mut().insert(held_by.clone());
                        req
                    },
                ));
                let mut stopping = stopping.clone();
                conns.spawn(async move {
                    let mut builder = hyper::server::conn::http1::Builder::new();
                    builder.timer(TokioTimer::new()).header_read_timeout(header_timeout);
                    let conn = builder.serve_connection(TokioIo::new(io), service).with_upgrades();
                    tokio::pin!(conn);
                    let result = tokio::select! {
                        result = conn.as_mut() => result,
                        // A member's connection never has to.
                        () = place.evicted() => {
                            tracing::debug!("connection from {peer} made way for a newer one");
                            return;
                        }
                        () = holder.left() => {
                            tracing::debug!("connection from {peer} ended: they left the room");
                            return;
                        }
                        () = stopped(&mut stopping) => {
                            conn.as_mut().graceful_shutdown();
                            conn.await
                        }
                    };
                    if let Err(e) = result {
                        tracing::debug!("connection from {peer} ended: {e}");
                    }
                });
            }
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
            _ = &mut stop => break,
        }
    }
    let _ = stopping_tx.send(true);
    while conns.join_next().await.is_some() {}
}

/// Returns once the server is stopping.
async fn stopped(stopping: &mut watch::Receiver<bool>) {
    // A dropped sender also means stopping.
    let _ = stopping.wait_for(|s| *s).await;
}

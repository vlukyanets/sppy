//! Work in the background whose result the window takes up in one of its next frames.

use std::future::Future;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

/// The work ended without a result: it panicked.
#[derive(Debug, PartialEq, Eq)]
pub struct Died;

pub struct Job<T>(Receiver<T>);

impl<T: Send + 'static> Job<T> {
    /// The window is drawn once more when `work` ends.
    pub fn start(
        rt: &tokio::runtime::Handle,
        ctx: &egui::Context,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Job<T> {
        let (tx, rx) = channel();
        let repaint = Repaint(ctx.clone());
        rt.spawn(async move {
            // Dropped last, also when `work` panics: the frame it asks for finds the end.
            let _repaint = repaint;
            let tx = tx;
            let _ = tx.send(work.await);
        });
        Job(rx)
    }

    /// How the work ended, once; `None` while it goes on.
    pub fn poll(&self) -> Option<Result<T, Died>> {
        match self.0.try_recv() {
            Ok(result) => Some(Ok(result)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(Died)),
        }
    }

    /// [`Job::poll`] for the work in `slot`, if there is any; once ended it leaves the slot.
    pub fn take(slot: &mut Option<Job<T>>) -> Option<Result<T, Died>> {
        let ended = slot.as_ref()?.poll()?;
        *slot = None;
        Some(ended)
    }
}

struct Repaint(egui::Context);

impl Drop for Repaint {
    fn drop(&mut self) {
        self.0.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_job_ends_once_and_asks_for_a_frame() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        for dies in [false, true] {
            let ctx = egui::Context::default();
            let (tx, repaints) = mpsc::channel();
            ctx.set_request_repaint_callback(move |_| {
                let _ = tx.send(());
            });
            let (go, wait) = tokio::sync::oneshot::channel::<()>();
            let mut slot = Some(Job::start(rt.handle(), &ctx, async move {
                let _ = wait.await;
                assert!(!dies, "as asked");
                7
            }));
            assert_eq!(Job::take(&mut slot), None);
            assert!(slot.is_some());
            go.send(()).unwrap();
            repaints.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(Job::take(&mut slot), Some(if dies { Err(Died) } else { Ok(7) }));
            assert!(slot.is_none());
            assert_eq!(Job::take(&mut slot), None);
        }
    }
}

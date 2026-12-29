//! Reading the shared folders so that one on a drive that does not answer cannot stop the
//! others. Whoever reads from such a drive is stuck in the system for as long as it is gone,
//! also after the player has given up and asked again: each try holds one more thread. From
//! the runtime's own threads for files they would sooner or later take all.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::sync::Mutex;
use std::task::{Context, Poll};

use futures_util::Stream;
use tokio::runtime::{Builder, Handle, Runtime};

/// How many reads of one folder may be under way. A read is short: this is enough for many
/// more players than a room takes.
const THREADS: usize = 64;

/// Threads for each shared folder, made when it is first read from.
#[derive(Default)]
pub struct Disks(Mutex<HashMap<PathBuf, Runtime>>);

impl Disks {
    /// The threads for files in the shared folder `root`.
    pub fn of(&self, root: &Path) -> std::io::Result<Disk> {
        let mut disks = self.0.lock().expect("disks lock");
        if let Some(runtime) = disks.get(root) {
            return Ok(Disk(runtime.handle().clone()));
        }
        // Nothing runs on it but reads of files, which have threads of their own.
        let runtime = Builder::new_current_thread()
            .max_blocking_threads(THREADS)
            .thread_name("sppy-disk")
            .build()?;
        let disk = Disk(runtime.handle().clone());
        disks.insert(root.to_owned(), runtime);
        Ok(disk)
    }
}

impl Drop for Disks {
    /// Without waiting for a read that may never end.
    fn drop(&mut self) {
        let disks = self.0.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        disks.drain().for_each(|(_, runtime)| runtime.shutdown_background());
    }
}

/// The threads for one shared folder.
#[derive(Clone)]
pub struct Disk(Handle);

impl Disk {
    /// What `look` returns, `None` if it panicked.
    pub async fn ask<T: Send + 'static>(
        &self,
        look: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        self.0.spawn_blocking(look).await.ok()
    }

    /// Run `work`, whose `tokio::fs` calls take this folder's threads.
    pub async fn run<T>(&self, work: impl Future<Output = T>) -> T {
        let mut work = pin!(work);
        std::future::poll_fn(|cx| {
            let _here = self.0.enter();
            work.as_mut().poll(cx)
        })
        .await
    }

    /// The same for a stream.
    pub fn stream<S: Stream + Unpin>(self, inner: S) -> DiskStream<S> {
        DiskStream { disk: self, inner }
    }
}

pub struct DiskStream<S> {
    disk: Disk,
    inner: S,
}

impl<S: Stream + Unpin> Stream for DiskStream<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<S::Item>> {
        let this = &mut *self;
        let _here = this.disk.0.enter();
        Pin::new(&mut this.inner).poll_next(cx)
    }
}

#[cfg(test)]
impl Disk {
    /// Every thread is held up until the sender is dropped.
    pub fn hang(&self) -> std::sync::mpsc::Sender<()> {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let rx = std::sync::Arc::new(Mutex::new(rx));
        for _ in 0..THREADS {
            let rx = rx.clone();
            self.0.spawn_blocking(move || {
                let _ = rx.lock().map(|rx| rx.recv());
            });
        }
        tx
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn a_look_takes_a_thread_of_its_folder() {
        let disks = Disks::default();
        let (gone, fine) =
            (disks.of(Path::new("gone")).unwrap(), disks.of(Path::new("fine")).unwrap());
        let hanging = gone.hang();
        let wait = Duration::from_millis(200);
        assert!(tokio::time::timeout(wait, gone.ask(|| 1)).await.is_err());
        assert_eq!(fine.ask(|| 2).await, Some(2));
        drop(hanging);
        assert_eq!(gone.ask(|| 3).await, Some(3));
    }
}

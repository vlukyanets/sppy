//! The system's window to pick a file or a folder. It may be open for minutes, or take long
//! to come up: sppy's own window goes on meanwhile.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::mpsc::{Receiver, TryRecvError};

use sppy_proto::ItemId;

/// What is being picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// One more of "My media folders".
    Folder,
    /// My own copy of an item.
    Copy(ItemId),
}

pub type Picked = Pin<Box<dyn Future<Output = Option<PathBuf>> + Send>>;

pub struct Picker {
    /// Opens the window (the system's; tests answer by themselves).
    pub open: Box<dyn Fn(Pick) -> Picked>,
    /// The one that is open.
    asked: Option<(Pick, Receiver<PathBuf>)>,
}

impl Default for Picker {
    fn default() -> Picker {
        Picker { open: Box::new(open), asked: None }
    }
}

fn open(pick: Pick) -> Picked {
    let dialog = rfd::AsyncFileDialog::new();
    match pick {
        Pick::Folder => {
            let picked = dialog.pick_folder();
            Box::pin(async { picked.await.map(PathBuf::from) })
        }
        Pick::Copy(_) => {
            let picked = dialog.pick_file();
            Box::pin(async { picked.await.map(PathBuf::from) })
        }
    }
}

impl Picker {
    /// One at a time: whether another may be opened.
    pub fn is_free(&self) -> bool {
        self.asked.is_none()
    }

    pub fn ask(&mut self, rt: &tokio::runtime::Handle, ctx: &egui::Context, pick: Pick) {
        if !self.is_free() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (picked, ctx) = ((self.open)(pick), ctx.clone());
        rt.spawn(async move {
            if let Some(path) = picked.await {
                let _ = tx.send(path);
            }
            drop(tx);
            ctx.request_repaint();
        });
        self.asked = Some((pick, rx));
    }

    /// What was picked, once. Nothing if the window was closed without.
    pub fn take(&mut self) -> Option<(Pick, PathBuf)> {
        let (pick, rx) = self.asked.as_ref()?;
        let picked = match rx.try_recv() {
            Ok(path) => Some((*pick, path)),
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => None,
        };
        self.asked = None;
        picked
    }

    /// An item's number means another item in the next room.
    pub fn leave_room(&mut self) {
        self.asked.take_if(|(pick, _)| matches!(pick, Pick::Copy(_)));
    }
}

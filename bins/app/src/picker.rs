//! The system's window to pick a file or a folder. It may be open for minutes, or take long
//! to come up: sppy's own window goes on meanwhile.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use sppy_proto::ItemId;

use crate::job::Job;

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
    asked: Option<Pick>,
    picking: Option<Job<Option<PathBuf>>>,
}

impl Default for Picker {
    fn default() -> Picker {
        Picker { open: Box::new(open), asked: None, picking: None }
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
        self.picking = Some(Job::start(rt, ctx, (self.open)(pick)));
        self.asked = Some(pick);
    }

    /// What was picked, once. Nothing if the window was closed without.
    pub fn take(&mut self) -> Option<(Pick, PathBuf)> {
        let ended = Job::take(&mut self.picking)?;
        let pick = self.asked.take()?;
        Some((pick, ended.ok().flatten()?))
    }

    /// An item's number means another item in the next room.
    pub fn leave_room(&mut self) {
        if self.asked.take_if(|pick| matches!(pick, Pick::Copy(_))).is_some() {
            self.picking = None;
        }
    }
}

//! Looking at folders that may not answer: a network drive whose server is gone can hold up
//! whoever asks for minutes, or for ever.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::oneshot;

/// A sleeping disk has mostly spun up by then.
const WAIT: Duration = Duration::from_secs(10);

/// What a look at a shared folder found.
#[derive(Debug)]
pub struct Seen {
    pub there: bool,
    /// Where it really is, all links followed; `None` if that is not known.
    pub real: Option<PathBuf>,
}

impl Seen {
    pub fn at(path: &Path) -> Seen {
        Seen { there: path.is_dir(), real: path.canonicalize().ok() }
    }
}

#[cfg(test)]
type Before = std::sync::Arc<dyn Fn(&Path) + Send + Sync>;

#[derive(Clone, Default)]
pub struct Looks {
    /// Tests: runs before each look, and may hold it up.
    #[cfg(test)]
    pub before: Option<Before>,
    /// Tests: the folder that is not waited for so long, whatever the machine is busy with.
    #[cfg(test)]
    pub short: Option<(PathBuf, Duration)>,
}

impl Looks {
    /// How long the folder may take before it counts as not there.
    #[cfg_attr(not(test), allow(unused_variables))]
    pub fn wait(&self, path: &Path) -> Duration {
        #[cfg(test)]
        if let Some((short, wait)) = &self.short
            && path.starts_with(short)
        {
            return *wait;
        }
        WAIT
    }

    /// What `look` finds at `path`, on a thread of its own, however long it takes. Not on
    /// the runtime's threads: it would wait for them when it stops.
    pub fn at<T: Send + 'static>(
        &self,
        path: &Path,
        look: impl FnOnce(&Path) -> T + Send + 'static,
    ) -> oneshot::Receiver<T> {
        let path = path.to_owned();
        #[cfg(test)]
        let before = self.before.clone();
        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || {
            #[cfg(test)]
            if let Some(before) = before {
                before(&path);
            }
            let _ = tx.send(look(&path));
        });
        rx
    }
}

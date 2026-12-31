//! Looking for a newer sppy and installing it. What the window shows of it is in
//! `ui/updates.rs`.

use std::path::PathBuf;

use sppy_client_core::update::{self, Installer, UpdateCheck};
use tokio::runtime::Handle;

use crate::job::Job;
use crate::updater::Updater;

pub struct Updates {
    /// Where the check asks (GitHub; tests put a local server here).
    pub url: String,
    /// Only an install made by the Windows installer has one: elsewhere sppy neither
    /// looks for updates nor installs them.
    pub updater: Option<Updater>,
    /// The last answer to "is there a newer sppy?".
    pub found: Option<UpdateCheck>,
    /// The banner about a newer version was closed.
    pub dismissed: bool,
    check: Option<Job<UpdateCheck>>,
    /// The check at start (when turned on) was made.
    start_check_done: bool,
    install: Install,
    /// Downloaded, but not installed: a room was joined meanwhile.
    ready: Option<(Installer, PathBuf)>,
}

/// How installing the newer version goes.
#[derive(Default)]
pub enum Install {
    #[default]
    No,
    /// It closes the app, and there is a room to leave: asked first. The question is about
    /// this one, whatever a check finds meanwhile.
    Asking {
        installer: Installer,
        /// Why the try before failed: still so if the answer is no.
        failed: Option<String>,
    },
    Downloading {
        installer: Installer,
        job: Job<Result<PathBuf, String>>,
        /// Leaving the room was agreed to before the download.
        confirmed: bool,
    },
    /// The installer runs once this app has closed, then starts the new version.
    Closing,
    Failed(String),
}

impl Install {
    /// It goes on by itself: there is nothing to click.
    pub fn busy(&self) -> bool {
        matches!(self, Install::Downloading { .. } | Install::Closing)
    }
}

impl Updates {
    pub fn new(updater: Option<Updater>) -> Updates {
        Updates {
            url: update::LATEST_RELEASE_URL.into(),
            updater,
            found: None,
            dismissed: false,
            check: None,
            start_check_done: false,
            install: Install::No,
            ready: None,
        }
    }

    pub fn install(&self) -> &Install {
        &self.install
    }

    pub fn checking(&self) -> bool {
        self.check.is_some()
    }

    /// Ask whether a newer sppy is out; the answer lands in `found`.
    pub fn check(&mut self, rt: &Handle, ctx: &egui::Context) {
        if self.checking() || self.updater.is_none() {
            return;
        }
        let url = self.url.clone();
        self.check =
            Some(Job::start(rt, ctx, async move { update::check(&url, update::CURRENT).await }));
    }

    /// Download the newer version the check found and install it: the app closes, the
    /// installer runs and starts the new version. In a room this asks first.
    pub fn install_found(&mut self, rt: &Handle, ctx: &egui::Context, in_a_room: bool) {
        let Some(UpdateCheck::Newer(release)) = &self.found else { return };
        let Some(installer) = release.installer.clone() else { return };
        if self.install.busy() {
            return;
        }
        if in_a_room {
            let failed = match std::mem::take(&mut self.install) {
                Install::Failed(e) => Some(e),
                Install::Asking { failed, .. } => failed,
                _ => None,
            };
            self.install = Install::Asking { installer, failed };
        } else {
            self.start(rt, ctx, installer, false);
        }
    }

    /// The question before leaving the room was answered.
    pub fn answer(&mut self, rt: &Handle, ctx: &egui::Context, yes: bool) {
        match std::mem::take(&mut self.install) {
            Install::Asking { installer, .. } if yes => self.start(rt, ctx, installer, true),
            Install::Asking { failed, .. } => {
                self.install = failed.map_or(Install::No, Install::Failed);
            }
            other => self.install = other,
        }
    }

    fn start(&mut self, rt: &Handle, ctx: &egui::Context, installer: Installer, confirmed: bool) {
        if let Some((_, msi)) = self.ready.take().filter(|(of, _)| *of == installer) {
            self.launch(ctx, Ok(msi));
            return;
        }
        let Some(dir) = self.updater.as_ref().map(|u| u.dir.clone()) else { return };
        let wanted = installer.clone();
        let job =
            Job::start(rt, ctx, async move { update::download_installer(&wanted, &dir).await });
        self.install = Install::Downloading { installer, job, confirmed };
    }

    /// Run the downloaded installer and close, or say why not.
    fn launch(&mut self, ctx: &egui::Context, downloaded: Result<PathBuf, String>) {
        let started = downloaded.and_then(|msi| {
            let updater = self.updater.as_ref().ok_or("this install does not update itself")?;
            (updater.launch)(&msi).map_err(|e| format!("cannot start the installer: {e}"))?;
            tracing::info!("installing {}; closing", msi.display());
            Ok(())
        });
        self.install = match started {
            Ok(()) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                Install::Closing
            }
            Err(e) => {
                tracing::warn!("update failed: {e}");
                Install::Failed(e)
            }
        };
    }

    /// Every frame: take up what has ended in the background.
    pub fn poll(&mut self, rt: &Handle, ctx: &egui::Context, at_start: bool, in_a_room: bool) {
        if !std::mem::replace(&mut self.start_check_done, true) && at_start {
            self.check(rt, ctx);
        }
        self.poll_install(ctx, in_a_room);
        let Some(ended) = Job::take(&mut self.check) else { return };
        let found = ended.unwrap_or_else(|_| UpdateCheck::Failed("the check stopped".to_owned()));
        if let UpdateCheck::Failed(e) = &found {
            tracing::info!("update check failed: {e}");
        }
        self.found = Some(found);
    }

    fn poll_install(&mut self, ctx: &egui::Context, in_a_room: bool) {
        let Install::Downloading { installer, job, confirmed } = &self.install else { return };
        let Some(ended) = job.poll() else { return };
        let downloaded = ended.unwrap_or_else(|_| Err("the download stopped".to_owned()));
        match downloaded {
            Ok(msi) if !confirmed && in_a_room => {
                let installer = installer.clone();
                self.ready = Some((installer.clone(), msi));
                self.install = Install::Asking { installer, failed: None };
            }
            downloaded => self.launch(ctx, downloaded),
        }
    }
}

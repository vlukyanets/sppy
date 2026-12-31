//! Application state and the top-level layout.

use sppy_client_core::api::{ClientHandle, Snapshot, UiCommand, UiEvent};
use sppy_common::link::ServerAddress;
use std::time::{Duration, Instant};

use sppy_client_core::config::{ClientConfig, ClientPaths, SavedServer};
use sppy_client_core::netaddr::{self, InviteHost, LocalIp};
use sppy_client_core::update::UpdateCheck;
use sppy_player::any::{AnyLauncher, PlayerSetup};
use sppy_server::ServerHandle;
use tokio::runtime::Runtime;
use tokio::sync::broadcast;

use crate::host::Hosting;
use crate::job::Job;
use crate::log::EventLog;
pub use crate::log::{ChatLine, LogKind};
use crate::picker::{Pick, Picker};
use crate::ui;

const LOG_LINES: usize = 300;
/// How many servers the join form remembers.
const SAVED_SERVERS: usize = 10;
const LOCAL_IPS_REFRESH: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Playlist,
    Library,
}

/// Purely visual state kept between frames.
pub struct UiState {
    pub address: String,
    pub nickname: String,
    pub log: EventLog,
    pub tab: Tab,
    /// Show notices (pauses, joins, …) in the chat panel.
    pub show_events: bool,
    pub last_error: Option<String>,
    pub room: RoomUi,
    /// In the last frame a server had let me in, and there was a room to leave (also one
    /// still being tried).
    was_in_room: (bool, bool),
    pub settings_open: bool,
    /// What the Settings window shows, while it is open.
    pub settings: Option<ui::settings::Edited>,
    /// The player could not start (shown as a banner with a Settings button).
    pub player_problem: Option<String>,
    /// [`Snapshot::broken`] as last shown.
    broken: Option<String>,
    /// This machine's addresses, refreshed while hosting or in the settings.
    pub local_ips: Vec<LocalIp>,
    local_ips_at: Option<Instant>,
    /// Folders the core searches for local copies, as last sent to it.
    pub media_folders: Vec<std::path::PathBuf>,
    /// An invite link that arrived while in a room (it is also in `address`).
    pub invite_received: Option<String>,
    /// Whether this app opens invite links: looked up when Settings open.
    pub link_handler: Option<Option<bool>>,
    pub link_handler_error: Option<String>,
    /// Sync thresholds in client.toml that were set back to their defaults on start.
    pub config_problems: Vec<String>,
    /// The last answer to "is there a newer sppy?".
    pub update: Option<UpdateCheck>,
    /// The banner about a newer version was closed.
    pub update_dismissed: bool,
    /// Installing the newer version, once asked to.
    pub install: Option<InstallState>,
    /// "Install" was clicked while in a room: asked once more, as it closes the app.
    pub confirm_install: bool,
    /// The window with the licenses of the libraries inside sppy, while open.
    pub licenses: Option<ui::about::LicensesWindow>,
}

/// What was typed, asked and looked for in the room one is in. Gone with the room: whatever
/// is about it belongs here.
#[derive(Default)]
pub struct RoomUi {
    pub library_query: String,
    pub library_search: crate::search::Search,
    /// The link being typed to add.
    pub url: String,
    /// The message being typed.
    pub chat: String,
    pub confirm_kick: Option<KickQuestion>,
    /// "Stop hosting" was clicked while others are in the room.
    pub confirm_stop_hosting: bool,
    /// A server folder about to stop being shared (asks first).
    pub confirm_unshare: Option<String>,
    pub server_folder_path: String,
    pub server_folder_name: String,
    /// The invite address being typed ("Other address…").
    pub custom_host: Option<String>,
    /// That field has just been opened: it gets the keyboard.
    pub focus_custom_host: bool,
}

/// Asked before someone is removed from the room.
#[derive(Debug, Clone)]
pub struct KickQuestion {
    pub id: sppy_proto::ParticipantId,
    pub nickname: String,
    /// Also change the invite link, so that the old one no longer lets them back.
    pub new_link: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum InstallState {
    Downloading,
    /// The installer runs once this app has closed, then starts the new version.
    Closing,
    Failed(String),
}

/// The runtime. At its end it does not wait for a disk that does not answer, as a plain
/// one would, for ever: the window is closed by then.
pub struct Background(Option<Runtime>);

/// How long it waits for what still reads or writes files.
const LAST_READS: Duration = Duration::from_secs(2);

/// How long a closing window waits for the own server to save its room and stop.
const LAST_SAVE: Duration = Duration::from_secs(10);

impl std::ops::Deref for Background {
    type Target = Runtime;

    fn deref(&self) -> &Runtime {
        self.0.as_ref().expect("there until it is dropped")
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_timeout(LAST_READS);
        }
    }
}

pub struct SppyApp {
    /// Runs the client core and the embedded server; must outlive the window.
    pub rt: Background,
    pub handle: ClientHandle,
    /// The server last joined with a link; `None` for the one running here.
    joined: Option<ServerAddress>,
    /// The address being joined, remembered for next time once the server lets one in.
    to_remember: Option<String>,
    /// Shared with the client core: changing it affects the next player launch.
    pub launcher: AnyLauncher,
    /// What the launcher starts now; Save restarts the player when the settings differ.
    pub player_setup: PlayerSetup,
    pub config: ClientConfig,
    pub paths: ClientPaths,
    pub ui: UiState,
    events: broadcast::Receiver<UiEvent>,
    hosting: Hosting,
    pub picker: Picker,
    /// Invite links handed over by later starts of the app.
    links: std::sync::mpsc::Receiver<String>,
    /// Where the update check asks (GitHub; tests put a local server here).
    pub update_url: String,
    update_check: Option<Job<UpdateCheck>>,
    /// The check at start (when turned on) was made.
    start_check_done: bool,
    /// Only an install made by the Windows installer has one: elsewhere sppy neither
    /// looks for updates nor installs them.
    pub updater: Option<crate::updater::Updater>,
    install_download: Option<Job<Result<std::path::PathBuf, String>>>,
    /// Whether leaving the room for the update was agreed to before the download.
    install_confirmed: bool,
    /// Downloaded, but a room was joined meanwhile: kept until installing it is agreed to.
    install_ready: Option<std::path::PathBuf>,
}

impl SppyApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        rt: Runtime,
        handle: ClientHandle,
        launcher: AnyLauncher,
        config: ClientConfig,
        paths: ClientPaths,
        link: Option<String>,
    ) -> Self {
        ui::theme::apply(&cc.egui_ctx);
        let (link_tx, links) = std::sync::mpsc::channel();
        let link_ctx = cc.egui_ctx.clone();
        crate::instance::listen(&rt, &paths.data_dir, move |link| {
            let _ = link_tx.send(link);
            link_ctx.request_repaint();
        });
        // Repaint whenever the core publishes a new snapshot or event.
        let ctx = cc.egui_ctx.clone();
        let mut state = handle.state.clone();
        let mut events = handle.subscribe_events();
        rt.spawn(async move {
            loop {
                tokio::select! {
                    r = state.changed() => if r.is_err() { return },
                    r = events.recv() => if matches!(r, Err(broadcast::error::RecvError::Closed)) { return },
                }
                ctx.request_repaint();
            }
        });
        let ui = UiState {
            address: link.unwrap_or_else(|| {
                config.servers.last().map(|s| s.address.clone()).unwrap_or_default()
            }),
            nickname: config.nickname.clone(),
            log: EventLog::new(LOG_LINES),
            tab: Tab::Playlist,
            show_events: true,
            last_error: None,
            room: RoomUi::default(),
            was_in_room: (false, false),
            settings_open: false,
            settings: None,
            player_problem: None,
            broken: None,
            local_ips: Vec::new(),
            local_ips_at: None,
            media_folders: config.media_folders(),
            invite_received: None,
            link_handler: None,
            link_handler_error: None,
            config_problems: Vec::new(),
            update: None,
            update_dismissed: false,
            install: None,
            confirm_install: false,
            licenses: None,
        };
        let updater = crate::updater::detect(&paths.cache_dir);
        let events = handle.subscribe_events();
        SppyApp {
            rt: Background(Some(rt)),
            handle,
            launcher,
            player_setup: config.player_setup(),
            config,
            paths,
            ui,
            events,
            hosting: Hosting::Off,
            picker: Picker::default(),
            links,
            update_url: sppy_client_core::update::LATEST_RELEASE_URL.into(),
            update_check: None,
            start_check_done: false,
            updater,
            joined: None,
            to_remember: None,
            install_download: None,
            install_confirmed: false,
            install_ready: None,
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.handle.state.borrow().clone()
    }

    pub fn send(&self, cmd: UiCommand) {
        let _ = self.handle.commands.send(cmd);
    }

    pub fn push_log(&mut self, kind: LogKind, text: String) {
        if kind == LogKind::Error {
            self.ui.last_error = Some(text.clone());
        }
        self.ui.log.push(kind, text);
    }

    /// Apply the player settings and restart the player with them.
    pub fn restart_player(&mut self) {
        self.player_setup = self.config.player_setup();
        self.launcher.set_setup(self.player_setup.clone());
        self.ui.player_problem = None;
        self.send(UiCommand::RestartPlayer);
    }

    /// The player opened, or is no longer needed: neither the banner nor the status line
    /// tells of it any more.
    fn player_problem_over(&mut self) {
        if let Some(problem) = self.ui.player_problem.take() {
            self.ui.last_error.take_if(|e| *e == problem);
        }
    }

    /// Join the server the form names.
    pub fn connect(&mut self) {
        let address = self.ui.address.trim().to_owned();
        self.joining(sppy_common::link::parse_address(&address).ok());
        self.to_remember = Some(address.clone());
        self.save_nickname();
        let nickname = self.ui.nickname.trim().to_owned();
        self.send(UiCommand::Connect { address, nickname });
    }

    /// Another try to join a room, at `server` or (`None`) the one running here. What went
    /// wrong in the last one is not about it, and a server still starting here does not take
    /// its user out of that room.
    fn joining(&mut self, server: Option<ServerAddress>) {
        if let Hosting::Starting { join, .. } = &mut self.hosting {
            *join = false;
        }
        self.joined = server;
        self.to_remember = None;
        self.ui.last_error = None;
    }

    /// Offer this server in the form next time.
    pub fn remember_server(&mut self, address: &str) {
        self.change_config(|c| {
            c.servers.retain(|s| s.address != address);
            c.servers.push(SavedServer { address: address.to_owned() });
            let old = c.servers.len().saturating_sub(SAVED_SERVERS);
            c.servers.drain(..old);
        });
    }

    /// Links to `site` play without asking from now on.
    pub fn trust_site(&mut self, site: &str) {
        self.change_config(|c| {
            if !c.trusted_sites.iter().any(|s| s.eq_ignore_ascii_case(site)) {
                c.trusted_sites.push(site.to_owned());
            }
        });
        self.send(UiCommand::SetTrustedSites(self.config.trusted_sites.clone()));
    }

    /// Changes and saves the config from outside the Settings window. If that is open, it
    /// gets the change too, or its Save would undo it; its own edits are not saved here.
    pub fn change_config(&mut self, change: impl Fn(&mut ClientConfig)) {
        change(&mut self.config);
        if let Some(edited) = &mut self.ui.settings {
            change(&mut edited.config);
        }
        self.save_config();
    }

    fn save_nickname(&mut self) {
        let nickname = self.ui.nickname.trim().to_owned();
        self.change_config(|c| c.nickname = nickname.clone());
    }

    pub fn save_config(&mut self) {
        match self.config.save(&self.paths.config_file) {
            // The file no longer has the values that were set back.
            Ok(()) => self.ui.config_problems.clear(),
            Err(e) => self.push_log(LogKind::Error, e.to_string()),
        }
    }

    /// Tell about sync thresholds in client.toml that were set back to their defaults.
    pub fn config_problems_found(&mut self, problems: Vec<sppy_client_core::config::Problem>) {
        for p in problems {
            let text = format!("client.toml: {} The default is used.", p.message);
            self.push_log(LogKind::Notice, text.clone());
            self.ui.config_problems.push(text);
        }
    }

    /// The embedded server while hosting.
    pub fn host(&self) -> Option<&ServerHandle> {
        match &self.hosting {
            Hosting::Running(host) => Some(host),
            _ => None,
        }
    }

    /// Start the embedded server; the client joins it once it is up.
    pub fn become_host(&mut self, ctx: &egui::Context) {
        let before = match std::mem::take(&mut self.hosting) {
            Hosting::Off => None,
            Hosting::Stopping(before) => Some(before),
            already => {
                self.hosting = already;
                return;
            }
        };
        self.ui.last_error = None;
        self.save_nickname();
        let (cfg, dir) = (self.config.host.clone(), self.paths.host_data_dir.clone());
        let (stopped, before_stopped) = tokio::sync::oneshot::channel();
        let job = Job::start(self.rt.handle(), ctx, async move {
            if let Some(before) = before {
                let _ = before.await;
            }
            drop(stopped);
            crate::host::become_host(cfg, dir).await.map_err(|e| e.to_string())
        });
        self.hosting = Hosting::Starting { job, join: true, before: before_stopped };
    }

    /// A clicked invite link reached this window: put it into the join form, never join
    /// on its own.
    fn take_links(&mut self, ctx: &egui::Context) {
        while let Ok(link) = self.links.try_recv() {
            let in_room = self.snapshot().connection.in_room();
            let host = sppy_common::link::parse_address(&link).map(|a| a.host).unwrap_or_default();
            tracing::info!("invite link to {host} received from another start of the app");
            self.ui.address = link.clone();
            self.ui.invite_received = in_room.then_some(link);
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    }

    /// Let the user pick a file or a folder; the answer is taken up once it is there.
    pub fn pick(&mut self, ctx: &egui::Context, pick: Pick) {
        self.picker.ask(self.rt.handle(), ctx, pick);
    }

    fn take_picked(&mut self) {
        match self.picker.take() {
            Some((Pick::Copy(item_id), path)) => {
                self.send(UiCommand::ChooseLocalFile { item_id, path });
            }
            Some((Pick::Folder, path)) => {
                // Without the Settings window there is nothing to add it to.
                if let Some(edited) = &mut self.ui.settings {
                    edited.share(&path);
                }
            }
            None => {}
        }
    }

    /// Join the room of the server running here again (after Disconnect).
    pub fn rejoin_own_room(&mut self) {
        self.joining(None);
        self.save_nickname();
        self.join_own_room();
    }

    fn join_own_room(&self) {
        let Some(host) = self.host() else { return };
        self.send(UiCommand::BecomeHostConnect {
            listen: host.local_addr,
            host_token: host.host_token.clone(),
            nickname: self.config.nickname.clone(),
            pin: host.cert_pin.clone(),
        });
    }

    /// Leave the room and stop the server running here; whoever is in it is disconnected.
    pub fn stop_hosting(&mut self) {
        self.send(UiCommand::Disconnect);
        self.hosting = match std::mem::take(&mut self.hosting) {
            Hosting::Running(host) => Hosting::Stopping(self.rt.spawn(host.shutdown())),
            other => other,
        };
    }

    /// Ask whether a newer sppy is out; the answer lands in `ui.update`.
    pub fn check_for_updates(&mut self, ctx: &egui::Context) {
        if self.update_check.is_some() || self.updater.is_none() {
            return;
        }
        let url = self.update_url.clone();
        self.update_check = Some(Job::start(self.rt.handle(), ctx, async move {
            sppy_client_core::update::check(&url, sppy_client_core::update::CURRENT).await
        }));
    }

    pub fn checking_for_updates(&self) -> bool {
        self.update_check.is_some()
    }

    /// Whether closing the app ends a room: this person's, or everyone's when hosting.
    pub fn in_a_room(&self) -> bool {
        use sppy_client_core::api::ConnState;
        let connection = self.handle.state.borrow().connection.clone();
        self.host().is_some() || connection == ConnState::Connecting || connection.in_room()
    }

    /// Download the newer version the check found and install it: the app closes, the
    /// installer runs and starts the new version. In a room this asks first, unless
    /// `confirmed`.
    pub fn install_update(&mut self, ctx: &egui::Context, confirmed: bool) {
        let Some(UpdateCheck::Newer(release)) = &self.ui.update else { return };
        let (Some(installer), Some(updater)) = (release.installer.clone(), &self.updater) else {
            return;
        };
        if self.install_download.is_some() {
            return;
        }
        if !confirmed && self.in_a_room() {
            self.ui.confirm_install = true;
            return;
        }
        if let Some(msi) = self.install_ready.take() {
            self.start_installer(ctx, Ok(msi));
            return;
        }
        self.install_confirmed = confirmed;
        let dir = updater.dir.clone();
        self.install_download = Some(Job::start(self.rt.handle(), ctx, async move {
            sppy_client_core::update::download_installer(&installer, &dir).await
        }));
        self.ui.install = Some(InstallState::Downloading);
    }

    fn poll_install(&mut self, ctx: &egui::Context) {
        let Some(ended) = Job::take(&mut self.install_download) else { return };
        let downloaded = ended.unwrap_or_else(|_| Err("the download stopped".to_owned()));
        if let Ok(msi) = &downloaded
            && !self.install_confirmed
            && self.in_a_room()
        {
            self.install_ready = Some(msi.clone());
            self.ui.install = None;
            self.ui.confirm_install = true;
            return;
        }
        self.start_installer(ctx, downloaded);
    }

    /// Run the downloaded installer and close, or say why not.
    fn start_installer(
        &mut self,
        ctx: &egui::Context,
        downloaded: Result<std::path::PathBuf, String>,
    ) {
        let started = downloaded.and_then(|msi| {
            let updater = self.updater.as_ref().ok_or("this install does not update itself")?;
            (updater.launch)(&msi).map_err(|e| format!("cannot start the installer: {e}"))?;
            tracing::info!("installing {}; closing", msi.display());
            Ok(())
        });
        self.ui.install = Some(match started {
            Ok(()) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                InstallState::Closing
            }
            Err(e) => {
                tracing::warn!("update failed: {e}");
                InstallState::Failed(e)
            }
        });
    }

    fn poll_update(&mut self, ctx: &egui::Context) {
        if !self.start_check_done {
            self.start_check_done = true;
            if self.config.check_updates {
                self.check_for_updates(ctx);
            }
        }
        self.poll_install(ctx);
        let Some(ended) = Job::take(&mut self.update_check) else { return };
        let found = ended.unwrap_or_else(|_| UpdateCheck::Failed("the check stopped".to_owned()));
        if let UpdateCheck::Failed(e) = &found {
            tracing::info!("update check failed: {e}");
        }
        self.ui.update = Some(found);
        self.install_ready = None;
    }

    pub fn host_starting(&self) -> bool {
        matches!(self.hosting, Hosting::Starting { .. })
    }

    fn poll_host(&mut self) {
        let Hosting::Starting { job, join, .. } = &self.hosting else { return };
        let Some(ended) = job.poll() else { return };
        let join = *join;
        match ended.unwrap_or_else(|_| Err("it stopped at once".to_owned())) {
            Ok(host) => {
                self.hosting = Hosting::Running(host);
                if join {
                    self.joined = None;
                    self.to_remember = None;
                    self.join_own_room();
                }
            }
            Err(e) => {
                self.hosting = Hosting::Off;
                self.push_log(LogKind::Error, format!("Cannot start the server: {e}"));
            }
        }
    }

    /// Hosts the invite link can use, and the index of the chosen one.
    pub fn invite_hosts(&self) -> (Vec<InviteHost>, usize) {
        let reachable = match self.host() {
            Some(host) => netaddr::reachable_via(&self.ui.local_ips, host.local_addr),
            None => Vec::new(),
        };
        let options =
            netaddr::invite_options(self.config.host.public_address.as_deref(), &reachable);
        let chosen = netaddr::pick_option(&options, self.config.invite_host.as_deref());
        (options, chosen)
    }

    /// Whether the room is, or would be, on the server running here.
    pub fn in_own_room(&self) -> bool {
        self.host().is_some() && self.joined.is_none()
    }

    /// Invite link for the room: at the address it was joined at, or for the embedded server
    /// the one chosen to be reached by.
    pub fn invite_link(&self, token: &str) -> Option<String> {
        if let Some(server) = &self.joined {
            return Some(ServerAddress { token: Some(token.into()), ..server.clone() }.to_link());
        }
        let host = self.host()?;
        let (port, pin) = (host.local_addr.port(), host.cert_pin.as_str());
        let (options, chosen) = self.invite_hosts();
        Some(match options.get(chosen) {
            Some(host) => host.link(port, token, pin),
            None => netaddr::invite_link(None, port, token, None, pin),
        })
    }

    /// Re-read the local addresses now and then: Wi-Fi or a VPN may come and go.
    fn refresh_local_ips(&mut self) {
        let needed = self.host().is_some() || self.ui.settings_open;
        if !needed || self.ui.local_ips_at.is_some_and(|t| t.elapsed() < LOCAL_IPS_REFRESH) {
            return;
        }
        self.ui.local_ips = netaddr::local_ips();
        self.ui.local_ips_at = Some(Instant::now());
    }

    /// Tell the core about changed media folders (it rescans them); `force` rescans anyway.
    pub fn apply_media_folders(&mut self, force: bool) {
        let folders = self.config.media_folders();
        if force || folders != self.ui.media_folders {
            self.ui.media_folders = folders.clone();
            self.send(UiCommand::SetMediaFolders(folders));
        }
    }

    fn drain_events(&mut self) {
        loop {
            match self.events.try_recv() {
                Ok(UiEvent::Chat(c)) => self.ui.log.push_chat(chat_line(c)),
                Ok(UiEvent::ChatHistory(h)) => {
                    self.ui.log.add_history(h.into_iter().map(chat_line).collect());
                }
                Ok(UiEvent::Notice(t)) => self.push_log(LogKind::Notice, t),
                Ok(UiEvent::Error(t)) => self.push_log(LogKind::Error, t),
                Ok(UiEvent::Motd(t)) => self.push_log(LogKind::Motd, t),
                Ok(UiEvent::PlayerUnavailable(t)) => {
                    self.ui.player_problem = Some(t.clone());
                    self.push_log(LogKind::Error, t);
                }
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    }

    /// Leaves the room and stops the embedded server when the window closes.
    fn shut_down(&mut self) {
        let _ = self.handle.commands.send(UiCommand::Disconnect);
        let hosting = std::mem::take(&mut self.hosting);
        let stopped = async {
            match hosting {
                Hosting::Off => {}
                // Nobody was in its room yet, but the one before may still be saving.
                Hosting::Starting { before, .. } => drop(before.await),
                Hosting::Running(host) => host.shutdown().await,
                Hosting::Stopping(stopped) => drop(stopped.await),
            }
        };
        let stopped = async { tokio::time::timeout(LAST_SAVE, stopped).await };
        if self.rt.block_on(stopped).is_err() {
            tracing::warn!("the own server did not stop in time; closing");
        }
    }
}

fn chat_line(c: sppy_proto::ChatMessage) -> ChatLine {
    ChatLine { from: c.nickname, text: c.text }
}

impl eframe::App for SppyApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events();
        self.take_links(ctx);
        self.take_picked();
        self.poll_host();
        if self.to_remember.is_some()
            && self.handle.state.borrow().connected()
            && let Some(address) = self.to_remember.take()
        {
            self.remember_server(&address);
        }
        self.poll_update(ctx);
        self.refresh_local_ips();
    }

    // eframe hands glow users the GL context here; sppy draws nothing of its own.
    #[cfg(not(windows))]
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shut_down();
    }

    #[cfg(windows)]
    fn on_exit(&mut self) {
        self.shut_down();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let snap = self.snapshot();
        let ctx = ui.ctx().clone();
        let in_room = snap.connection.in_room();
        let now = (snap.me.is_some(), in_room);
        let before = std::mem::replace(&mut self.ui.was_in_room, now);
        if (before.0 && !now.0) || (before.1 && !now.1) {
            self.ui.room = RoomUi::default();
            // With what Ctrl+Z would bring back into its fields.
            ctx.data_mut(|d| d.remove_by_type::<egui::text_edit::TextEditState>());
            self.ui.log.leave_room();
            self.picker.leave_room();
            // The next room starts the player anew.
            self.player_problem_over();
        }
        if snap.player_open {
            self.player_problem_over();
        }
        let broken_before = std::mem::replace(&mut self.ui.broken, snap.broken.clone());
        if let Some(why) = broken_before.filter(|_| snap.broken.is_none()) {
            self.ui.last_error.take_if(|e| e.ends_with(&why));
        }
        if !in_room {
            // There is no room to leave: the join form has the link.
            self.ui.invite_received = None;
        }
        if in_room {
            let top = ui::theme::panel_frame(ui, egui::Margin::symmetric(14, 8));
            egui::Panel::top("connect")
                .frame(top)
                .show(ui, |ui| ui::connect::show(self, ui, &snap));
        }
        let bottom = ui::theme::panel_frame(ui, egui::Margin::symmetric(14, 4));
        egui::Panel::bottom("status").frame(bottom).show(ui, |ui| ui::status_line(self, ui, &snap));
        ui::settings::show(self, &ctx, &snap);
        ui::participants::kick_dialog(self, &ctx, &snap);
        ui::connect::stop_hosting_dialog(self, &ctx, &snap);
        ui::updates::confirm_dialog(self, &ctx);
        ui::about::licenses_window(self, &ctx);
        if snap.room.is_none() {
            let content = ui::theme::content_frame(ui);
            egui::CentralPanel::default().frame(content).show(ui, |ui| {
                ui::banners(self, ui, &snap);
                if !in_room {
                    ui::connect::join_card(self, ui, &snap);
                }
            });
            return;
        }
        let side = ui::theme::panel_frame(ui, egui::Margin::symmetric(14, 10));
        egui::Panel::left("people")
            .frame(side)
            .resizable(true)
            .default_size(300.0)
            .min_size(240.0)
            .max_size(460.0)
            .show(ui, |ui| {
                // The chat keeps its place: what does not fit above it scrolls.
                egui::ScrollArea::vertical()
                    .max_height((ui.available_height() - ui::chat::MIN_HEIGHT).max(60.0))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui::theme::section(ui, "Participants");
                        ui::participants::show(self, ui, &snap);
                        if snap.is_host {
                            ui.add_space(6.0);
                            ui::host::show(self, ui, &snap);
                        }
                    });
                ui.add_space(8.0);
                ui::chat::show(self, ui, snap.connected());
            });
        let content = ui::theme::content_frame(ui);
        egui::CentralPanel::default().frame(content).show(ui, |ui| {
            // However much there is to tell, the player's buttons stay in view below it.
            let room = (ui.available_height() - ui::playlist::NOW_PLAYING_HEIGHT).max(60.0);
            egui::ScrollArea::vertical()
                .id_salt("banners")
                .max_height(room)
                .auto_shrink([false, true])
                .show(ui, |ui| ui::banners(self, ui, &snap));
            ui::playlist::now_playing(self, ui, &snap);
            ui.add_space(10.0);
            ui::theme::segmented(
                ui,
                &mut self.ui.tab,
                &[(Tab::Playlist, "Playlist"), (Tab::Library, "Library")],
            );
            ui.add_space(6.0);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                match self.ui.tab {
                    Tab::Playlist => ui::playlist::show(self, ui, &snap),
                    Tab::Library => ui::library::show(self, ui, &snap),
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_ends_although_a_disk_does_not_answer() {
        let rt = Background(Some(Runtime::new().unwrap()));
        let (answer, answers) = std::sync::mpsc::channel::<()>();
        let (started, reading) = std::sync::mpsc::channel();
        rt.spawn_blocking(move || {
            started.send(()).unwrap();
            let _ = answers.recv();
        });
        reading.recv().unwrap();
        let (ended, end) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(rt);
            ended.send(()).unwrap();
        });
        let end = end.recv_timeout(Duration::from_secs(20));
        drop(answer);
        end.expect("it waits for the disk");
    }

    use crate::testing;

    fn hosts(c: &UiCommand) -> Option<()> {
        matches!(c, UiCommand::BecomeHostConnect { .. }).then_some(())
    }

    /// The server saves the room as its last act.
    fn saved(app: &testing::TestApp) -> bool {
        app.harness.state().paths.host_data_dir.join("state.json").exists()
    }

    #[test]
    fn closing_the_window_waits_for_a_server_that_is_stopping() {
        let mut app = testing::app(testing::config());
        app.become_host();
        app.wait_for("the host to join", hosts);
        assert!(!saved(&app));
        app.harness.state_mut().stop_hosting();
        app.harness.state_mut().shut_down();
        assert!(saved(&app));
    }

    /// Nobody was in its room yet. Looking through the folders may take it long.
    #[test]
    fn closing_the_window_does_not_wait_for_a_server_that_is_starting() {
        let mut app = testing::app(testing::config());
        let ctx = app.harness.ctx.clone();
        let state = app.harness.state_mut();
        let job = Job::start(state.rt.handle(), &ctx, std::future::pending());
        let (_, before) = tokio::sync::oneshot::channel();
        state.hosting = Hosting::Starting { job, join: true, before };
        let closed = Instant::now();
        state.shut_down();
        assert!(closed.elapsed() < Duration::from_secs(2), "{:?}", closed.elapsed());
    }

    #[test]
    fn closing_the_window_waits_for_the_server_before_the_one_that_is_starting() {
        let mut app = testing::app(testing::config());
        app.become_host();
        app.wait_for("the host to join", hosts);
        app.harness.state_mut().stop_hosting();
        app.become_host();
        app.harness.state_mut().shut_down();
        assert!(saved(&app));
    }

    /// Whoever joins a friend meanwhile stays there; the server runs on, as after leaving
    /// its room.
    #[test]
    fn the_own_server_does_not_take_me_out_of_a_room_joined_meanwhile() {
        for address in ["sppys://friend.example/x", "no address"] {
            let mut app = testing::app(testing::config());
            app.become_host();
            app.harness.state_mut().ui.address = address.into();
            app.harness.state_mut().connect();
            app.wait_for_label("Back to my room");
            let sent = app.sent();
            assert!(sent.iter().any(|c| matches!(c, UiCommand::Connect { .. })), "{sent:?}");
            assert_eq!(sent.iter().find_map(hosts), None, "{sent:?}");
        }
    }
}

//! Headless sppy server.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Parser, Subcommand};
use sppy_common::link;
use sppy_server::{ServerConfig, paths, tls, tokens};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "sppy-server", version, about = "Headless sppy server")]
struct Cli {
    /// Config file (default: <config dir>/sppy/server.toml).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Data directory for tokens and state (default: <data dir>/sppy/server).
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the server (default).
    Run,
    /// Print the host and invite tokens and links.
    PrintTokens {
        /// Of this room instead of the main one.
        #[arg(long)]
        room: Option<String>,
    },
    /// Generate a new host token.
    RotateHostToken {
        /// Of this room instead of the main one.
        #[arg(long)]
        room: Option<String>,
    },
    /// Generate a new invite token.
    RotateInvite {
        /// Of this room instead of the main one.
        #[arg(long)]
        room: Option<String>,
    },
    /// Make a new certificate (if its key may have leaked) and print the new links: the
    /// old ones stop working once the server restarts.
    RotateCert,
    /// Rooms besides the main one: each has its own links, people and playlist; all share
    /// the media folders, which only the main room's host changes.
    #[command(subcommand)]
    Room(RoomCommand),
    /// Show the licenses of the libraries built into sppy-server (through a pager in a
    /// terminal: $PAGER, else less).
    ShowLicenses,
}

#[derive(Subcommand)]
enum RoomCommand {
    /// List the rooms with their links.
    List,
    /// Add a room (letters, digits, - and _); a running server opens it at once.
    Add { name: String },
    /// Remove a room: its links stop working, its playlist is gone.
    Remove { name: String },
}

/// The directory of `room` (the main one when `None`), which must exist.
fn room_dir(data_dir: &Path, room: Option<&str>) -> anyhow::Result<PathBuf> {
    match room {
        None | Some(sppy_server::rooms::MAIN) => Ok(data_dir.to_path_buf()),
        Some(name) if sppy_server::rooms::list(data_dir).iter().any(|r| r == name) => {
            Ok(sppy_server::rooms::room_dir(data_dir, name))
        }
        Some(name) => anyhow::bail!("no room {name:?} (see: sppy-server room list)"),
    }
}

fn show_licenses() -> anyhow::Result<()> {
    sppy_licenses::show(&sppy_licenses::SERVER.document(), true).context("show the licenses")
}

fn load_config(path: &Path) -> anyhow::Result<ServerConfig> {
    match std::fs::read_to_string(path) {
        Ok(text) => ServerConfig::from_toml(&text)
            .with_context(|| format!("invalid config {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!("config {} not found, using defaults", path.display());
            Ok(ServerConfig::default())
        }
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// `(invite link, host link)`: to `public_address` if set, else to `fallback_ip` (this
/// machine's address) or the address the server is bound to.
fn links(
    config: &ServerConfig,
    t: &tokens::Tokens,
    fallback_ip: Option<IpAddr>,
    pin: &str,
) -> (String, String) {
    let bound = config.listen.ip();
    let ip = if bound.is_unspecified() { fallback_ip } else { Some(bound) };
    let link = |token: &str| {
        link::invite_link(config.public_address.as_deref(), config.listen.port(), token, ip, pin)
    };
    (link(&t.invite), link(&t.host))
}

/// The tokens and links of one room, headed by its name unless it is the main one.
fn print_room(config: &ServerConfig, room: Option<&str>, t: &tokens::Tokens, pin: &str) {
    if let Some(name) = room.filter(|r| *r != sppy_server::rooms::MAIN) {
        println!("Room {name}:");
    }
    print!("{}", tokens_text(config, t, link::first_non_loopback_ip(), pin));
}

fn print_address_hint(config: &ServerConfig) {
    if let Some(hint) = address_hint(config) {
        println!();
        println!("{hint}");
    }
}

/// What to tell about `public_address` under the links, if anything.
fn address_hint(config: &ServerConfig) -> Option<&'static str> {
    match config.public_address.as_deref() {
        None => Some(
            "If others reach this server by another name or address (e.g. a Tailscale\n\
             name), set public_address in the config to put it into the links.",
        ),
        Some(p) if !p.trim().is_empty() && link::parse_address(p).is_err() => Some(
            "public_address in the config is not an address, so the links carry this\n\
             machine's own: write host, host:port, or sppys://host:port for a TLS proxy.",
        ),
        Some(_) => None,
    }
}

/// Every room besides the main one, with its links.
fn print_other_rooms(config: &ServerConfig, data_dir: &Path, pin: &str) {
    for name in sppy_server::rooms::list(data_dir) {
        let dir = sppy_server::rooms::room_dir(data_dir, &name);
        println!();
        match tokens::load_or_create(&dir) {
            Ok((t, _)) => print_room(config, Some(&name), &t, pin),
            // The other rooms are fine, and the server runs without this one.
            Err(e) => println!("Room {name}: cannot be opened: {e}"),
        }
    }
}

fn tokens_text(config: &ServerConfig, t: &tokens::Tokens, ip: Option<IpAddr>, pin: &str) -> String {
    let (invite, host) = links(config, t, ip, pin);
    format!(
        "invite token: {}\nhost token:   {}\n\n\
         Invite link (for friends):  {invite}\n\
         Host link (keep it secret): {host}\n",
        t.invite, t.host
    )
}

/// Ends when the server is asked to stop: Ctrl-C, or SIGTERM as service managers send it.
/// Both are caught from the call on, not only once it is waited for.
#[cfg(unix)]
fn stop_asked() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let (mut int, mut term) = (signal(SignalKind::interrupt())?, signal(SignalKind::terminate())?);
    Ok(async move {
        tokio::select! {
            _ = int.recv() => {}
            _ = term.recv() => {}
        }
    })
}

/// Ends when the server is asked to stop with Ctrl-C, caught from the call on.
#[cfg(windows)]
fn stop_asked() -> std::io::Result<impl Future<Output = ()>> {
    let mut ctrl_c = tokio::signal::windows::ctrl_c()?;
    Ok(async move {
        ctrl_c.recv().await;
    })
}

/// How long the program waits at its end for what still reads the disk.
const LAST_READS: std::time::Duration = std::time::Duration::from_secs(2);

fn main() -> anyhow::Result<()> {
    // Before there are other threads: one that logs just as the log is turned on could silence
    // that line for good (see clippy.toml).
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let runtime = tokio::runtime::Runtime::new().context("tokio runtime")?;
    let result = runtime.block_on(run());
    // Dropped, it would wait for as long as a disk does not answer. The state is saved.
    runtime.shutdown_timeout(LAST_READS);
    result
}

async fn run() -> anyhow::Result<()> {
    let cli = Cli::parse();
    // Needs no config or data: it says only what is inside this file.
    if matches!(cli.command, Some(Command::ShowLicenses)) {
        return show_licenses();
    }
    let data_dir = cli.data_dir.unwrap_or_else(paths::default_data_dir);
    let config_path = cli.config.unwrap_or_else(paths::default_config_path);
    let config = load_config(&config_path)?;
    match cli.command.unwrap_or(Command::Run) {
        Command::PrintTokens { room } => {
            let (dir, pin) =
                (room_dir(&data_dir, room.as_deref())?, tls::load_or_create(&data_dir)?.pin);
            print_room(&config, room.as_deref(), &tokens::load_or_create(&dir)?.0, &pin);
            print_address_hint(&config);
        }
        Command::RotateHostToken { room } => {
            let (dir, pin) =
                (room_dir(&data_dir, room.as_deref())?, tls::load_or_create(&data_dir)?.pin);
            print_room(&config, room.as_deref(), &tokens::rotate_host(&dir)?, &pin);
            print_address_hint(&config);
        }
        Command::RotateInvite { room } => {
            let (dir, pin) =
                (room_dir(&data_dir, room.as_deref())?, tls::load_or_create(&data_dir)?.pin);
            print_room(&config, room.as_deref(), &tokens::rotate_invite(&dir)?, &pin);
            print_address_hint(&config);
        }
        Command::RotateCert => {
            let pin = tls::rotate(&data_dir)?.pin;
            println!("New certificate made: the links pin it, so all of them change.");
            println!();
            print_room(&config, None, &tokens::load_or_create(&data_dir)?.0, &pin);
            print_other_rooms(&config, &data_dir, &pin);
            print_address_hint(&config);
            println!();
            println!("Restart the server to use it; until then it keeps the old one. Then hand");
            println!("out the new links: the old ones no longer connect.");
        }
        Command::Room(RoomCommand::List) => {
            if sppy_server::rooms::list(&data_dir).is_empty() {
                println!("No rooms besides the main one. Add one: sppy-server room add <name>");
            } else {
                let pin = tls::load_or_create(&data_dir)?.pin;
                print_other_rooms(&config, &data_dir, &pin);
                print_address_hint(&config);
            }
        }
        Command::Room(RoomCommand::Add { name }) => {
            let t = sppy_server::rooms::add(&data_dir, &name)?;
            let pin = tls::load_or_create(&data_dir)?.pin;
            print_room(&config, Some(&name), &t, &pin);
            print_address_hint(&config);
        }
        Command::Room(RoomCommand::Remove { name }) => {
            sppy_server::rooms::remove(&data_dir, &name)?;
            println!("Room {name} removed. A running server closes it within a moment.");
        }
        Command::ShowLicenses => show_licenses()?,
        Command::Run => {
            let mut stop = Box::pin(stop_asked().context("cannot wait for Ctrl-C")?);
            // Folders the host adds or removes from the app are saved into this file.
            let options = sppy_server::StartOptions {
                config_file: Some(config_path),
                require_media_root: true,
            };
            let (shown, data_dir_shown) = (config.clone(), data_dir.clone());
            // In a task of its own: it reads the disk, which may not answer.
            let start = tokio::spawn(sppy_server::start_with(config, data_dir, options));
            let handle = tokio::select! {
                started = start => started.context("the start failed")??,
                () = &mut stop => {
                    tracing::info!("stopped before the start was over");
                    // Returning would wait for the disk; nobody was in yet, nothing to save.
                    std::process::exit(0);
                }
            };
            // Every start, not only the first: the links are how anyone gets in.
            let tokens =
                tokens::Tokens { host: handle.host_token.clone(), invite: handle.invite_token() };
            let shown = ServerConfig { listen: handle.local_addr, ..shown };
            print_room(&shown, None, &tokens, &handle.cert_pin);
            print_other_rooms(&shown, &data_dir_shown, &handle.cert_pin);
            print_address_hint(&shown);
            stop.await;
            tracing::info!("shutting down");
            handle.shutdown().await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens() -> tokens::Tokens {
        tokens::Tokens { host: "HOST".into(), invite: "INV".into() }
    }

    #[test]
    fn tokens_and_links_come_in_the_same_order() {
        let text = tokens_text(&ServerConfig::default(), &tokens(), None, "PIN");
        let labels: Vec<&str> =
            text.lines().filter_map(|l| l.split(':').next()).filter(|l| !l.is_empty()).collect();
        assert_eq!(
            labels[..4],
            [
                "invite token",
                "host token",
                "Invite link (for friends)",
                "Host link (keep it secret)"
            ],
            "{text}"
        );
    }

    #[test]
    fn links_use_the_public_address_else_the_bound_one_or_this_machine() {
        for (public_address, listen, address) in [
            (Some("box.ts.net"), "0.0.0.0:9000", "box.ts.net:9000"),
            (None, "0.0.0.0:8740", "192.168.1.5:8740"),
            (None, "100.64.0.7:8740", "100.64.0.7:8740"),
        ] {
            let config = ServerConfig {
                public_address: public_address.map(Into::into),
                listen: listen.parse().unwrap(),
                ..ServerConfig::default()
            };
            let this_machine = Some("192.168.1.5".parse().unwrap());
            assert_eq!(
                links(&config, &tokens(), this_machine, "PIN"),
                (format!("sppys://{address}/INV#PIN"), format!("sppys://{address}/HOST#PIN"))
            );
        }
    }

    /// A public address that is not one is pointed out: the links fell back to this
    /// machine's address.
    #[test]
    fn a_public_address_that_is_not_one_is_pointed_out() {
        let bad =
            ServerConfig { public_address: Some("sppy://box:9000".into()), ..Default::default() };
        assert_eq!(links(&bad, &tokens(), None, "P").0, "sppys://127.0.0.1:8740/INV#P");
        assert!(address_hint(&bad).is_some_and(|h| h.contains("not an address")));
        let named = ServerConfig { public_address: Some("box:9000".into()), ..Default::default() };
        assert_eq!(address_hint(&named), None);
        assert!(address_hint(&ServerConfig::default()).is_some_and(|h| h.contains("Tailscale")));
    }
}

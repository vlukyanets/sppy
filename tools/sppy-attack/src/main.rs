//! sppy-attack: hostile and broken traffic against a sppy server, or the sppy app, to see
//! that they hold. Use it only against servers and apps of your own.

mod client;
mod net;
mod report;
mod room;
mod server;
mod transport;
mod waits;

use std::net::SocketAddr;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use report::{Report, Verdict};

#[derive(Parser)]
#[command(
    name = "sppy-attack",
    about = "Try to break a sppy server, or the sppy app, with hostile traffic. Only against your own.",
    after_help = "The server attacks need an invite link of the server (sppys://). Some \
                  join the room: run them against a room you can spare."
)]
struct Cli {
    /// An attack that had nothing to judge counts as one that could not run (exit code 2):
    /// for a server set up so that all of them can.
    #[arg(long, global = true)]
    strict: bool,
    #[command(subcommand)]
    attack: Attack,
}

/// `all` in two halves, for two servers at the same time.
#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Part {
    /// Those about what the room waits for: mostly waiting themselves.
    Waits,
    /// The others.
    Rest,
}

#[derive(Subcommand)]
enum Attack {
    /// Every server attack below, one after another, with a summary.
    All {
        link: String,
        /// The server's host link: lets `lag` and `never-there` turn "Room waits" on.
        #[arg(long)]
        host_link: Option<String>,
        /// Only this half of them.
        #[arg(long)]
        part: Option<Part>,
    },
    /// Many idle TCP connections.
    ConnFlood {
        link: String,
        #[arg(long, default_value_t = 300)]
        count: usize,
    },
    /// Requests whose headers never end.
    Slowloris {
        link: String,
        #[arg(long, default_value_t = 100)]
        count: usize,
    },
    /// WebSockets that never say Hello.
    Pending {
        link: String,
        #[arg(long, default_value_t = 40)]
        count: usize,
    },
    /// Guessed tokens and other protocol versions.
    Tokens {
        link: String,
        #[arg(long, default_value_t = 200)]
        tries: usize,
    },
    /// Odd Hellos: huge, invisible or broken nicknames, broken first messages.
    HelloFuzz { link: String },
    /// A joined client sending what the server cannot read, again and again.
    Garbage { link: String },
    /// A joined client sending messages as fast as it can.
    Flood { link: String },
    /// A guest flipping Ready while another counts what it receives.
    Amplify { link: String },
    /// Tricky links in the playlist, and too many changes.
    Playlist { link: String },
    /// Chat lines that would pass for someone else.
    Spoof { link: String },
    /// Claimed lags; with the host link, "Room waits" is turned on first.
    Lag {
        link: String,
        #[arg(long)]
        host_link: Option<String>,
    },
    /// A guest always catching up with a room that waits, and never there.
    NeverThere {
        link: String,
        #[arg(long)]
        host_link: Option<String>,
    },
    /// A guest pretending to buffer for ever.
    FakeStall { link: String },
    /// Guests who hold up the start of an item and vanish without a Bye.
    Ghosts { link: String },
    /// The invite link changed as fast as the host can. LINK does not work afterwards, so
    /// this is not part of `all`.
    NewLink {
        link: String,
        #[arg(long)]
        host_link: String,
    },
    /// The media files without a token, with made-up ids, odd ranges, many at once.
    Media { link: String },
    /// Whether the server serves anything without TLS (it must not).
    Plain { link: String },
    /// Session tokens used twice, raced, or for media after they were used.
    Resume { link: String },
    /// A guest sending the host's commands.
    Privilege { link: String },
    /// Positions, speeds, ids and sizes at the ends of their types.
    Values { link: String },
    /// Titles and lengths a player reports: long, hidden characters, again and again.
    Titles { link: String },
    /// A playlist at its size limit moved again and again, with one participant not reading.
    BigPlaylist { link: String },
    /// A guest seeking, pausing and playing as fast as it can.
    SeekStorm { link: String },
    /// A guest stalling again and again, before and after the room is told not to wait.
    Delays { link: String },
    /// Reports about an earlier start of the item.
    OldRun { link: String },
    /// A guest's player reporting something new nonstop.
    ReportFlood { link: String },
    /// WebSocket frames written by hand: huge, fragmented, unmasked, reserved.
    Frames { link: String },
    /// Idle connections from many addresses (127.0.0.x: only on the server's machine).
    Crowd {
        link: String,
        #[arg(long, default_value_t = 30)]
        addresses: u8,
        #[arg(long, default_value_t = 20)]
        each: usize,
    },
    /// Wrong tokens as fast as they go, while a member's chat is timed.
    HubStall {
        link: String,
        #[arg(long, default_value_t = 8)]
        seconds: u64,
    },
    /// A hostile server for the sppy app: connect the app to it and watch.
    FakeServer {
        #[arg(long, default_value = "127.0.0.1:18799")]
        listen: SocketAddr,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let target = |link: &str| net::Target::parse(link);
    let mut not_run = 0;
    let mut one = |r: Result<Report>| -> Vec<Report> {
        match r {
            Ok(r) => vec![r],
            Err(e) => {
                println!("   could not run it: {e:#}");
                not_run += 1;
                Vec::new()
            }
        }
    };
    let reports = match cli.attack {
        Attack::FakeServer { listen } => return client::fake_server(listen).await,
        Attack::All { link, host_link, part } => {
            let t = target(&link)?;
            let host = host_link.as_deref().map(target).transpose()?;
            let mut all = Vec::new();
            if part != Some(Part::Rest) {
                all.extend(one(waits::lag(&t, host.as_ref()).await));
                t.free_places().await;
                all.extend(one(waits::never_there(&t, host.as_ref()).await));
                t.free_places().await;
                all.extend(one(waits::fake_stall(&t).await));
                t.free_places().await;
                all.extend(one(waits::ghosts(&t).await));
                t.free_places().await;
                all.extend(one(room::delays(&t).await));
                t.free_places().await;
            }
            if part != Some(Part::Waits) {
                all.extend(one(server::plain(&t).await));
                t.free_places().await;
                all.extend(one(server::tokens(&t, 200).await));
                t.free_places().await;
                all.extend(one(server::hello_fuzz(&t).await));
                t.free_places().await;
                all.extend(one(server::garbage(&t).await));
                t.free_places().await;
                all.extend(one(server::flood(&t).await));
                t.free_places().await;
                all.extend(one(server::amplify(&t).await));
                t.free_places().await;
                all.extend(one(server::playlist(&t).await));
                t.free_places().await;
                all.extend(one(server::spoof(&t).await));
                t.free_places().await;
                all.extend(one(server::media(&t).await));
                t.free_places().await;
                all.extend(one(room::resume(&t).await));
                t.free_places().await;
                all.extend(one(room::privilege(&t).await));
                t.free_places().await;
                all.extend(one(room::values(&t).await));
                t.free_places().await;
                all.extend(one(room::titles(&t).await));
                t.free_places().await;
                all.extend(one(room::seek_storm(&t).await));
                t.free_places().await;
                all.extend(one(room::big_playlist(&t).await));
                t.free_places().await;
                all.extend(one(room::old_run(&t).await));
                t.free_places().await;
                all.extend(one(room::report_flood(&t).await));
                t.free_places().await;
                all.extend(one(transport::frames(&t).await));
                t.free_places().await;
                all.extend(one(transport::hub_stall(&t, 8).await));
                t.free_places().await;
                all.extend(one(server::pending(&t, 40).await));
                t.free_places().await;
                all.extend(one(server::slowloris(&t, 100).await));
                t.free_places().await;
                all.extend(one(server::conn_flood(&t, 300).await));
                t.free_places().await;
                all.extend(one(transport::crowd(&t, 30, 20).await));
                t.free_places().await;
            }
            all
        }
        Attack::ConnFlood { link, count } => one(server::conn_flood(&target(&link)?, count).await),
        Attack::Slowloris { link, count } => one(server::slowloris(&target(&link)?, count).await),
        Attack::Pending { link, count } => one(server::pending(&target(&link)?, count).await),
        Attack::Tokens { link, tries } => one(server::tokens(&target(&link)?, tries).await),
        Attack::HelloFuzz { link } => one(server::hello_fuzz(&target(&link)?).await),
        Attack::Garbage { link } => one(server::garbage(&target(&link)?).await),
        Attack::Flood { link } => one(server::flood(&target(&link)?).await),
        Attack::Amplify { link } => one(server::amplify(&target(&link)?).await),
        Attack::Playlist { link } => one(server::playlist(&target(&link)?).await),
        Attack::Spoof { link } => one(server::spoof(&target(&link)?).await),
        Attack::Lag { link, host_link } => {
            let host = host_link.as_deref().map(target).transpose()?;
            one(waits::lag(&target(&link)?, host.as_ref()).await)
        }
        Attack::NeverThere { link, host_link } => {
            let host = host_link.as_deref().map(target).transpose()?;
            one(waits::never_there(&target(&link)?, host.as_ref()).await)
        }
        Attack::FakeStall { link } => one(waits::fake_stall(&target(&link)?).await),
        Attack::Ghosts { link } => one(waits::ghosts(&target(&link)?).await),
        Attack::NewLink { link, host_link } => {
            one(waits::new_link(&target(&link)?, &target(&host_link)?).await)
        }
        Attack::Media { link } => one(server::media(&target(&link)?).await),
        Attack::Plain { link } => one(server::plain(&target(&link)?).await),
        Attack::Resume { link } => one(room::resume(&target(&link)?).await),
        Attack::Privilege { link } => one(room::privilege(&target(&link)?).await),
        Attack::Values { link } => one(room::values(&target(&link)?).await),
        Attack::Titles { link } => one(room::titles(&target(&link)?).await),
        Attack::BigPlaylist { link } => one(room::big_playlist(&target(&link)?).await),
        Attack::SeekStorm { link } => one(room::seek_storm(&target(&link)?).await),
        Attack::Delays { link } => one(room::delays(&target(&link)?).await),
        Attack::OldRun { link } => one(room::old_run(&target(&link)?).await),
        Attack::ReportFlood { link } => one(room::report_flood(&target(&link)?).await),
        Attack::Frames { link } => one(transport::frames(&target(&link)?).await),
        Attack::Crowd { link, addresses, each } => {
            one(transport::crowd(&target(&link)?, addresses, each).await)
        }
        Attack::HubStall { link, seconds } => {
            one(transport::hub_stall(&target(&link)?, seconds).await)
        }
    };
    println!("\n== summary");
    for r in &reports {
        let tag = match r.verdict {
            Verdict::Ok => "OK  ",
            Verdict::Weak => "WEAK",
            Verdict::Info => "INFO",
        };
        println!("   [{tag}] {:<12} {}", r.name, r.summary);
    }
    if not_run > 0 {
        println!("   {not_run} could not run: see above");
    }
    let weak = reports.iter().filter(|r| r.verdict == Verdict::Weak).count();
    if weak > 0 {
        std::process::exit(1);
    }
    let nothing = reports.iter().filter(|r| r.verdict == Verdict::Info).count();
    if not_run > 0 || (cli.strict && nothing > 0) {
        std::process::exit(2);
    }
    Ok(())
}

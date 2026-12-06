//! sppy-attack: hostile and broken traffic against a sppy server, or the sppy app, to see
//! that they hold. Use it only against servers and apps of your own.

mod client;
mod net;
mod report;
mod server;

use std::net::SocketAddr;

use anyhow::Result;
use clap::{Parser, Subcommand};
use report::{Report, Verdict};

#[derive(Parser)]
#[command(
    name = "sppy-attack",
    about = "Try to break a sppy server, or the sppy app, with hostile traffic. Only against your own.",
    after_help = "The server attacks need an invite link of the server (sppys://). Some \
                  join the room: run them against a room you can spare."
)]
struct Cli {
    #[command(subcommand)]
    attack: Attack,
}

#[derive(Subcommand)]
enum Attack {
    /// Every server attack below, one after another, with a summary.
    All {
        link: String,
        /// The server's host link: lets `lag` turn "Room waits" on.
        #[arg(long)]
        host_link: Option<String>,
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
    /// A claimed lag of an hour; with the host link, "Room waits" is turned on first.
    Lag {
        link: String,
        #[arg(long)]
        host_link: Option<String>,
    },
    /// The media files without a token, with made-up ids, odd ranges, many at once.
    Media { link: String },
    /// Whether the server serves anything without TLS (it must not).
    Plain { link: String },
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
    let one = |r: Result<Report>| -> Vec<Report> {
        match r {
            Ok(r) => vec![r],
            Err(e) => {
                println!("   could not run it: {e:#}");
                Vec::new()
            }
        }
    };
    let reports = match cli.attack {
        Attack::FakeServer { listen } => return client::fake_server(listen).await,
        Attack::All { link, host_link } => {
            let t = target(&link)?;
            let host = host_link.as_deref().map(target).transpose()?;
            let mut all = Vec::new();
            all.extend(one(server::plain(&t).await));
            all.extend(one(server::tokens(&t, 200).await));
            all.extend(one(server::hello_fuzz(&t).await));
            all.extend(one(server::garbage(&t).await));
            all.extend(one(server::flood(&t).await));
            all.extend(one(server::amplify(&t).await));
            all.extend(one(server::playlist(&t).await));
            all.extend(one(server::spoof(&t).await));
            all.extend(one(server::lag(&t, host.as_ref()).await));
            all.extend(one(server::media(&t).await));
            all.extend(one(server::pending(&t, 40).await));
            all.extend(one(server::slowloris(&t, 100).await));
            all.extend(one(server::conn_flood(&t, 300).await));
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
            one(server::lag(&target(&link)?, host.as_ref()).await)
        }
        Attack::Media { link } => one(server::media(&target(&link)?).await),
        Attack::Plain { link } => one(server::plain(&target(&link)?).await),
    };
    println!("\n== summary");
    for r in &reports {
        let tag = match r.verdict {
            Verdict::Ok => "OK  ",
            Verdict::Weak => "WEAK",
            Verdict::Info => "INFO",
        };
        println!("   [{tag}] {:<11} {}", r.name, r.summary);
    }
    let weak = reports.iter().filter(|r| r.verdict == Verdict::Weak).count();
    if weak > 0 {
        std::process::exit(1);
    }
    Ok(())
}

//! The `sppy-server` program as its user runs it.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn server(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sppy-server"));
    cmd.arg("--config").arg(dir.join("server.toml")).arg("--data-dir").arg(dir.join("data"));
    cmd
}

/// Start the server and return the invite link it prints.
fn invite_link_printed_by_run(dir: &Path) -> String {
    let mut child = server(dir).arg("run").stdout(Stdio::piped()).spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let mut seen = Vec::new();
    let found: Option<String> = loop {
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(line) => match line.strip_prefix("Invite link (for friends):") {
                Some(link) => break Some(link.trim().to_string()),
                None => seen.push(line),
            },
            Err(_) => break None,
        }
    };
    child.kill().unwrap();
    child.wait().unwrap();
    found.unwrap_or_else(|| {
        panic!("no invite link printed on start; it printed:\n{}", seen.join("\n"))
    })
}

fn local_config(dir: &Path) {
    std::fs::write(dir.join("server.toml"), "listen = \"127.0.0.1:0\"\n").unwrap();
}

#[test]
fn the_first_start_creates_the_tokens_and_prints_the_links() {
    let dir = tempfile::tempdir().unwrap();
    local_config(dir.path());
    let link = invite_link_printed_by_run(dir.path());
    let saved = std::fs::read_to_string(dir.path().join("data/tokens.toml")).unwrap();
    let addr = sppy_common::link::parse_address(&link).unwrap();
    assert!(saved.contains(addr.token.as_deref().unwrap()), "{link}\n{saved}");
    // Encrypted, pinning the certificate the server made and keeps next to the tokens.
    let cert = std::fs::read(dir.path().join("data/tls-cert.der")).unwrap();
    assert!(addr.secure, "{link}");
    assert_eq!(addr.pin, Some(sppy_common::link::cert_pin(&cert)), "{link}");
}

#[test]
fn every_later_start_prints_the_links_again() {
    let dir = tempfile::tempdir().unwrap();
    local_config(dir.path());
    let out = server(dir.path()).arg("print-tokens").output().unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    let invite = out.lines().find_map(|l| l.strip_prefix("invite token: ")).unwrap().to_string();
    let link = invite_link_printed_by_run(dir.path());
    let addr = sppy_common::link::parse_address(&link).unwrap();
    assert_eq!(addr.token.as_deref(), Some(invite.as_str()), "{link}");
    assert_ne!(addr.port, 0, "the port the server got, not 0: {link}");
}

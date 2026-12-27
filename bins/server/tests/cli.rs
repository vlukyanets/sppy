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
    assert!(link.starts_with("sppys://"), "{link}");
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

/// How service managers and `kill` ask a program to end: the state is saved as on Ctrl-C.
#[cfg(unix)]
#[test]
fn sigterm_stops_the_server_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    local_config(dir.path());
    let mut child = server(dir.path()).arg("run").stdout(Stdio::piped()).spawn().unwrap();
    let mut printed = BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok);
    assert!(printed.any(|l| l.starts_with("Host link")), "it did not start");
    let pid = child.id().to_string();
    assert!(Command::new("kill").args(["-TERM", &pid]).status().unwrap().success());
    let status = child.wait().unwrap();
    assert!(status.success(), "{status}");
    assert!(dir.path().join("data/state.json").exists(), "nothing saved");
}

/// How the server ended; `None` if it had to be killed.
#[cfg(unix)]
fn ended_in_time(child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    None
}

/// A disk that does not answer while the library is scanned.
#[cfg(unix)]
#[test]
fn sigterm_stops_the_server_while_a_scan_hangs() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let config = "listen = \"127.0.0.1:0\"\nhash_delay_ms = 0\n";
    std::fs::write(dir.path().join("server.toml"), config).unwrap();
    std::fs::create_dir(dir.path().join("data")).unwrap();
    // Reading a pipe waits for as long as someone holds its other end and writes nothing.
    let cache = dir.path().join("data/library-cache.json");
    assert!(Command::new("mkfifo").arg(&cache).status().unwrap().success());
    let mut child = server(dir.path()).arg("run").stdout(Stdio::piped()).spawn().unwrap();
    let mut printed = BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok);
    // Opens once the server reads it: first for the quick scan before the start.
    let open = || std::fs::OpenOptions::new().write(true).open(&cache).unwrap();
    open().write_all(b"[]").unwrap();
    assert!(printed.any(|l| l.starts_with("Host link")), "it did not start");
    let held = open();
    let pid = child.id().to_string();
    assert!(Command::new("kill").args(["-TERM", &pid]).status().unwrap().success());
    let ended = ended_in_time(&mut child);
    drop(held);
    assert!(ended.is_some_and(|s| s.success()), "{ended:?}");
    assert!(dir.path().join("data/state.json").exists(), "nothing saved");
}

/// A disk that does not answer while the server starts: it can still be told to stop.
#[cfg(unix)]
#[test]
fn sigterm_ends_a_start_that_hangs() {
    let dir = tempfile::tempdir().unwrap();
    local_config(dir.path());
    std::fs::create_dir(dir.path().join("data")).unwrap();
    // Reading a pipe waits for as long as someone holds its other end and writes nothing.
    let state = dir.path().join("data/state.json");
    assert!(Command::new("mkfifo").arg(&state).status().unwrap().success());
    let mut child = server(dir.path()).arg("run").stdout(Stdio::null()).spawn().unwrap();
    // Opens once the server reads it.
    let held = std::fs::OpenOptions::new().write(true).open(&state).unwrap();
    let pid = child.id().to_string();
    assert!(Command::new("kill").args(["-TERM", &pid]).status().unwrap().success());
    let ended = ended_in_time(&mut child);
    drop(held);
    assert!(ended.is_some_and(|s| s.success()), "{ended:?}");
}

/// A room whose tokens cannot be read is named; the server runs, the other links are shown.
#[test]
fn a_broken_room_is_named_and_the_others_are_shown() {
    let dir = tempfile::tempdir().unwrap();
    local_config(dir.path());
    for room in ["movies", "shows"] {
        assert!(run_cli(dir.path(), &["room", "add", room]).0);
    }
    std::fs::write(dir.path().join("data/rooms/movies/tokens.toml"), "host = 1").unwrap();
    let (ok, list) = run_cli(dir.path(), &["room", "list"]);
    assert!(ok && invite_links(&list).len() == 1, "{list}");
    assert!(list.contains("Room movies: ") && list.contains("Room shows:"), "{list}");
}

fn run_cli(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = server(dir).args(args).output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap();
    (out.status.success(), text)
}

fn invite_links(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.strip_prefix("Invite link (for friends):"))
        .map(|l| l.trim().to_owned())
        .collect()
}

/// Rooms are added, listed and removed from the command line; each has its own links,
/// and the server prints them all on start.
#[test]
fn rooms_from_the_command_line() {
    let dir = tempfile::tempdir().unwrap();
    local_config(dir.path());
    let (ok, added) = run_cli(dir.path(), &["room", "add", "movies"]);
    assert!(ok, "{added}");
    let movies = invite_links(&added);
    assert_eq!(movies.len(), 1, "{added}");
    let (ok, again) = run_cli(dir.path(), &["room", "add", "movies"]);
    assert!(!ok && again.contains("already exists"), "{again}");

    let (_, list) = run_cli(dir.path(), &["room", "list"]);
    assert!(list.contains("movies") && invite_links(&list).contains(&movies[0]), "{list}");
    let (_, printed) = run_cli(dir.path(), &["print-tokens", "--room", "movies"]);
    assert_eq!(invite_links(&printed), movies, "{printed}");
    let (_, rotated) = run_cli(dir.path(), &["rotate-invite", "--room", "movies"]);
    assert_ne!(invite_links(&rotated), movies, "a new invite for that room");

    // Without --room: the main room.
    let token = |link: &str| sppy_common::link::parse_address(link).unwrap().token;
    let link = invite_link_printed_by_run(dir.path());
    let (_, main) = run_cli(dir.path(), &["print-tokens"]);
    let main = invite_links(&main);
    assert_eq!((main.len(), token(&main[0])), (1, token(&link)));

    let (ok, removed) = run_cli(dir.path(), &["room", "remove", "movies"]);
    assert!(ok, "{removed}");
    let (_, list) = run_cli(dir.path(), &["room", "list"]);
    assert!(!list.contains("movies"), "{list}");
}

/// A new certificate (its key may have leaked): every link gets the new pin, the tokens
/// stay, and the server uses it from its next start.
#[test]
fn rotate_cert_makes_a_new_certificate_and_prints_the_new_links() {
    let dir = tempfile::tempdir().unwrap();
    local_config(dir.path());
    let (_, room) = run_cli(dir.path(), &["room", "add", "movies"]);
    let old_link = invite_link_printed_by_run(dir.path());
    let old = sppy_common::link::parse_address(&old_link).unwrap();
    let old_cert = std::fs::read(dir.path().join("data/tls-cert.der")).unwrap();

    let (ok, out) = run_cli(dir.path(), &["rotate-cert"]);
    assert!(ok, "{out}");
    let cert = std::fs::read(dir.path().join("data/tls-cert.der")).unwrap();
    assert_ne!(cert, old_cert);
    let pin = sppy_common::link::cert_pin(&cert);
    let links = invite_links(&out);
    assert_eq!(links.len(), 2, "the main room and movies: {out}");
    for link in &links {
        let addr = sppy_common::link::parse_address(link).unwrap();
        assert_eq!(addr.pin.as_deref(), Some(pin.as_str()), "{link}");
    }
    let main = sppy_common::link::parse_address(&links[0]).unwrap();
    assert_eq!(main.token, old.token, "the tokens stay");
    assert!(out.contains("Restart the server"), "{out}");
    let movies = invite_links(&room)[0].clone();
    let token = |link: &str| sppy_common::link::parse_address(link).unwrap().token;
    assert_eq!(token(&links[1]), token(&movies));

    // The next start uses the new certificate.
    let after = sppy_common::link::parse_address(&invite_link_printed_by_run(dir.path())).unwrap();
    assert_eq!(after.pin, Some(pin));
}

/// The licenses of the libraries inside, from the program alone: no config is read, so a
/// broken one does not stand in the way.
#[test]
fn licenses_are_shown_without_reading_the_config() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("server.toml"), "this is = not toml [").unwrap();
    // Not a terminal: printed, no pager.
    let out = server(dir.path()).arg("show-licenses").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("Third-party software in sppy-server\n"), "{text:.200}");
    assert!(text.contains("- tokio ") && text.contains("- axum "), "names the libraries");
    assert!(!dir.path().join("data").exists(), "nothing written");
}

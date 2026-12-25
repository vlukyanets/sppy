//! The command line: `--version`, `--help` and `show-licenses` answer in the terminal;
//! anything else starts the window (an invite link among the arguments fills in the join
//! form).

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Window { link: Option<String> },
    Print(String),
    ShowLicenses,
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Command {
    let args: Vec<String> = args.into_iter().collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        Command::Print(help())
    } else if args.iter().any(|a| a == "-V" || a == "--version") {
        Command::Print(crate::ui::version_text())
    } else if args.first().is_some_and(|a| a == "show-licenses") {
        Command::ShowLicenses
    } else {
        Command::Window { link: crate::links::link_from_args(args) }
    }
}

fn help() -> String {
    format!(
        "{} - watch videos together, in sync

Usage: sppy [INVITE_LINK]
       sppy show-licenses

  INVITE_LINK    sppys://host:port/token#pin: fills in the join form (an sppy window that is
                 already open gets it instead). sppy never joins by itself.
  show-licenses  Show the licenses of the libraries built into sppy (through a pager
                 in a terminal: $PAGER, else less)

Options:
  -h, --help     Print this help
  -V, --version  Print the version

Environment:
  SPPY_HOME      Keep the config, data and cache under this folder (e.g. to run two
                 instances side by side)
",
        crate::ui::version_text()
    )
}

/// Release builds on Windows have no console of their own: write to the one sppy was
/// started from, if any.
#[cfg(windows)]
pub fn attach_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: plain Win32 call without pointers; failing (no parent console) is fine.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(windows))]
pub fn attach_console() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn version_and_help_print_instead_of_opening_the_window() {
        let Command::Print(version) = parse(args(&["--version"])) else { panic!() };
        assert!(version.starts_with(&format!("sppy {}", env!("CARGO_PKG_VERSION"))));
        let protocol = format!("protocol v{}", sppy_proto::PROTOCOL_VERSION);
        assert!(version.ends_with(&protocol), "{version}");
        assert_eq!(parse(args(&["-V"])), Command::Print(version));
        let Command::Print(help) = parse(args(&["--help"])) else { panic!() };
        assert!(help.contains("Usage: sppy") && help.contains("--version"), "{help}");
        assert_eq!(parse(args(&["-h", "--version"])), Command::Print(help), "help wins");
    }

    #[test]
    fn show_licenses_is_a_command() {
        assert_eq!(parse(args(&["show-licenses"])), Command::ShowLicenses);
        let Command::Print(help) = parse(args(&["show-licenses", "--help"])) else { panic!() };
        assert!(help.contains("show-licenses"), "{help}");
        // Only as the command, not as some other argument.
        let link = "sppys://example.org:8740/abc";
        assert_eq!(
            parse(args(&[link, "show-licenses"])),
            Command::Window { link: Some(link.into()) }
        );
    }

    #[test]
    fn anything_else_opens_the_window() {
        assert_eq!(parse(args(&[])), Command::Window { link: None });
        let link = "sppys://example.org:8740/abc";
        assert_eq!(parse(args(&["--whatever", link])), Command::Window { link: Some(link.into()) });
    }
}

//! Invite links: taking one from the command line, and making the system open such links
//! with this app (only when the user asks for it in Settings).

use std::path::Path;

/// Longer arguments are not invite links.
const MAX_LINK_LEN: usize = 2048;
const SCHEME: &str = "sppys";

/// The invite link among the program's arguments, if there is one.
pub fn link_from_args(args: impl IntoIterator<Item = String>) -> Option<String> {
    args.into_iter().map(|a| a.trim().to_owned()).find(|a| is_invite_link(a))
}

/// `sppys://host[:port]/<token>[#<pin>]`, and nothing else.
pub fn is_invite_link(text: &str) -> bool {
    text.len() <= MAX_LINK_LEN
        && text.starts_with(&format!("{SCHEME}://"))
        && sppy_common::link::parse_address(text).is_ok_and(|a| a.token.is_some())
}

// What each system needs is built on all of them, so that the tests run everywhere.

/// The name of the desktop entry that opens the links (Linux).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const DESKTOP_FILE: &str = "sppy-link.desktop";

/// A desktop entry that runs `exe` with the clicked link. `SPPY_HOME`, when set, is kept,
/// so that a separate instance (e.g. a test one) opens its own links.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn desktop_entry(exe: &Path, sppy_home: Option<&Path>) -> String {
    let mut exec = Vec::new();
    if let Some(home) = sppy_home {
        exec.push(quote_exec_arg("env"));
        exec.push(quote_exec_arg(&format!("SPPY_HOME={}", home.display())));
    }
    exec.push(quote_exec_arg(&exe.display().to_string()));
    exec.push("%u".to_owned());
    let mime = format!("x-scheme-handler/{SCHEME};");
    format!(
        "[Desktop Entry]\nType=Application\nName=sppy\nComment=Open sppy invite links\n\
         Exec={}\nMimeType={mime}\nNoDisplay=true\nTerminal=false\n",
        exec.join(" ")
    )
}

/// One argument of a desktop entry's `Exec` key, quoted as the specification asks.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn quote_exec_arg(arg: &str) -> String {
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            // `%` is a field code in Exec; a literal one is doubled.
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    // The desktop file format itself escapes backslashes once more.
    out.replace('\\', "\\\\")
}

/// Whether the desktop entry `entry` runs what `wanted` does: after the app was moved it
/// names a program that is no longer there.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn runs_the_same(entry: &str, wanted: &str) -> bool {
    let exec = |text: &str| text.lines().find(|l| l.starts_with("Exec=")).map(str::to_owned);
    exec(entry).is_some() && exec(entry) == exec(wanted)
}

/// The command Windows runs for a clicked link.
#[cfg_attr(not(windows), allow(dead_code))]
fn open_command(exe: &Path) -> String {
    format!("\"{}\" \"%1\"", exe.display())
}

/// `reg.exe` arguments that make Windows open the links with `exe` (per user, no admin).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn reg_add_commands(exe: &Path) -> Vec<Vec<String>> {
    let open = open_command(exe);
    let key = format!(r"HKCU\Software\Classes\{SCHEME}");
    [
        vec!["add".into(), key.clone(), "/ve".into(), "/d".into(), format!("URL:{SCHEME} link")],
        vec![
            "add".into(),
            key.clone(),
            "/v".into(),
            "URL Protocol".into(),
            "/d".into(),
            String::new(),
        ],
        vec!["add".into(), format!(r"{key}\shell\open\command"), "/ve".into(), "/d".into(), open],
    ]
    .into_iter()
    .map(|mut c| {
        c.push("/f".into());
        c
    })
    .collect()
}

/// `reg.exe` arguments that remove what [`reg_add_commands`] added.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn reg_delete_commands() -> Vec<Vec<String>> {
    vec![vec!["delete".into(), format!(r"HKCU\Software\Classes\{SCHEME}"), "/f".into()]]
}

/// Whether this app opens the links; `None` where that cannot be told or changed here.
pub fn is_registered() -> Option<bool> {
    os::is_registered()
}

/// Make the system open `sppys://` links with this executable.
pub fn register() -> Result<(), String> {
    os::register()
}

/// Undo [`register`].
pub fn unregister() -> Result<(), String> {
    os::unregister()
}

#[cfg(target_os = "linux")]
mod os {
    use std::path::PathBuf;
    use std::process::Command;

    use super::{DESKTOP_FILE, SCHEME, desktop_entry, runs_the_same};

    fn applications_dir() -> Option<PathBuf> {
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
        Some(data.join("applications"))
    }

    fn xdg_mime(args: &[&str]) -> Result<String, String> {
        let out = Command::new("xdg-mime")
            .args(args)
            .output()
            .map_err(|e| format!("cannot run xdg-mime: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "xdg-mime failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    pub fn is_registered() -> Option<bool> {
        let (exe, home) = this_program().ok()?;
        let entry = std::fs::read_to_string(applications_dir()?.join(DESKTOP_FILE));
        let installed =
            entry.is_ok_and(|e| runs_the_same(&e, &desktop_entry(&exe, home.as_deref())));
        let handler =
            xdg_mime(&["query", "default", &format!("x-scheme-handler/{SCHEME}")]).ok()?;
        let ours = handler == DESKTOP_FILE;
        Some(installed && ours)
    }

    /// What a link starts: this program, with its `SPPY_HOME` if it has one.
    fn this_program() -> Result<(PathBuf, Option<PathBuf>), String> {
        let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
        Ok((exe, std::env::var_os("SPPY_HOME").map(PathBuf::from)))
    }

    pub fn register() -> Result<(), String> {
        let (exe, home) = this_program()?;
        let dir = applications_dir().ok_or("cannot find ~/.local/share/applications")?;
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let file = dir.join(DESKTOP_FILE);
        std::fs::write(&file, desktop_entry(&exe, home.as_deref()))
            .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
        xdg_mime(&["default", DESKTOP_FILE, &format!("x-scheme-handler/{SCHEME}")])?;
        Ok(())
    }

    pub fn unregister() -> Result<(), String> {
        let dir = applications_dir().ok_or("cannot find ~/.local/share/applications")?;
        match std::fs::remove_file(dir.join(DESKTOP_FILE)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("cannot remove {DESKTOP_FILE}: {e}")),
        }
    }
}

#[cfg(windows)]
mod os {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};

    use super::{SCHEME, open_command, reg_add_commands, reg_delete_commands};

    /// No console window flashing up for `reg.exe`.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn reg(args: &[String]) -> Result<(), String> {
        let out = Command::new("reg")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("cannot run reg: {e}"))?;
        if !out.status.success() {
            return Err(format!("reg failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(())
    }

    pub fn is_registered() -> Option<bool> {
        let exe = std::env::current_exe().ok()?;
        let key = format!(r"Software\Classes\{SCHEME}\shell\open\command");
        Some(default_value(&key).is_some_and(|c| c.eq_ignore_ascii_case(&open_command(&exe))))
    }

    /// The default value of `key` of this user, a text. Not from what `reg.exe` prints: that
    /// is in the console's code page, which has no letters for some names.
    fn default_value(key: &str) -> Option<String> {
        let key: Vec<u16> = key.encode_utf16().chain([0]).collect();
        // Longer than the longest path, with quotes and the link's place.
        let mut text = vec![0u16; 33_000];
        let mut bytes = (text.len() * 2) as u32;
        // SAFETY: `key` ends with a zero, `text` has room for `bytes` bytes, and all of them
        // live until the call returns; a null name asks for the default value.
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                std::ptr::null(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                text.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if result != ERROR_SUCCESS {
            return None;
        }
        let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
        Some(String::from_utf16_lossy(&text[..end]))
    }

    pub fn register() -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
        for c in reg_add_commands(&exe) {
            reg(&c)?;
        }
        Ok(())
    }

    pub fn unregister() -> Result<(), String> {
        for c in reg_delete_commands() {
            // A key that is not there is fine.
            let _ = reg(&c);
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod os {
    pub fn is_registered() -> Option<bool> {
        None
    }
    pub fn register() -> Result<(), String> {
        Err("not supported on this system".into())
    }
    pub fn unregister() -> Result<(), String> {
        Err("not supported on this system".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_link_is_taken_from_the_arguments() {
        let link = "sppys://box.ts.net:8740/abc";
        assert_eq!(link_from_args(args(&[link])).as_deref(), Some(link));
        assert_eq!(
            link_from_args(args(&["--flag", " sppys://h/t "])).as_deref(),
            Some("sppys://h/t")
        );
        for not_a_link in [
            "",
            "sppys://h:8740",
            "sppys://h/t/x",
            "http://h/t",
            "h:8740/t",
            "--sppys://h/t",
            "sppy://h/t",
        ] {
            assert_eq!(link_from_args(args(&[not_a_link])), None, "{not_a_link:?}");
        }
        let long = format!("sppys://h/{}", "a".repeat(MAX_LINK_LEN));
        assert_eq!(link_from_args(args(&[&long])), None);
    }

    #[test]
    fn desktop_entry_runs_this_program_with_the_link() {
        let e = desktop_entry(Path::new("/opt/sppy/sppy"), None);
        assert!(e.contains("\nExec=\"/opt/sppy/sppy\" %u\n"), "{e}");
        assert!(e.contains("\nMimeType=x-scheme-handler/sppys;\n"), "{e}");
        assert!(e.starts_with("[Desktop Entry]\n"));
        let e = desktop_entry(Path::new("/x/sppy"), Some(Path::new("/tmp/test home")));
        assert!(e.contains("Exec=\"env\" \"SPPY_HOME=/tmp/test home\" \"/x/sppy\" %u"), "{e}");
    }

    /// Another copy of the app, or this one before it was moved, does not count.
    #[test]
    fn an_entry_for_another_place_does_not_open_the_links_here() {
        let here = desktop_entry(Path::new("/opt/sppy/sppy"), None);
        assert!(runs_the_same(&here, &here));
        assert!(!runs_the_same(&desktop_entry(Path::new("/old/sppy"), None), &here));
        let test = desktop_entry(Path::new("/opt/sppy/sppy"), Some(Path::new("/tmp/test")));
        assert!(!runs_the_same(&test, &here));
        assert!(!runs_the_same("", ""));
    }

    #[test]
    fn exec_arguments_are_escaped() {
        // `"`, `$`, backquote and backslash are escaped, then backslashes once more for the file.
        assert_eq!(quote_exec_arg(r#"a"b$c`d\e"#), r#""a\\"b\\$c\\`d\\\\e""#);
        assert_eq!(quote_exec_arg("50%"), "\"50%%\"");
    }

    #[test]
    fn windows_registry_entries_open_the_links() {
        let cmds = reg_add_commands(Path::new(r"C:\Program Files\sppy\sppy.exe"));
        assert_eq!(cmds.len(), 3);
        let open = &cmds[2];
        assert_eq!(open[1], r"HKCU\Software\Classes\sppys\shell\open\command");
        assert_eq!(open[4], r#""C:\Program Files\sppy\sppy.exe" "%1""#);
        assert!(cmds.iter().all(|c| c.last().map(String::as_str) == Some("/f")));
        assert_eq!(reg_delete_commands(), [["delete", r"HKCU\Software\Classes\sppys", "/f"]]);
    }
}

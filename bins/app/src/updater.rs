//! Updating sppy in place. Only an install made by the Windows installer updates itself
//! (and only it looks for updates at all): a package manager, an unpacked archive or a
//! build from source is updated the way it was put there.

use std::path::{Path, PathBuf};

/// Starts the downloaded installer once this app has quit, then the new sppy.
pub type Launch = Box<dyn Fn(&Path) -> std::io::Result<()>>;

pub struct Updater {
    /// Where the downloaded installer goes.
    pub dir: PathBuf,
    pub launch: Launch,
}

/// The updater of this install, when the Windows installer made it.
pub fn detect(cache_dir: &Path) -> Option<Updater> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().ok()?;
        let local = std::env::var_os("LOCALAPPDATA")?;
        if !is_installed_copy(&exe, Path::new(&local)) {
            return None;
        }
        Some(Updater {
            dir: cache_dir.join("update"),
            launch: Box::new(move |msi| windows::launch(msi, &exe)),
        })
    }
    #[cfg(not(windows))]
    {
        let _ = cache_dir;
        None
    }
}

/// Whether `exe` is where the installer puts sppy (bins/app/installer/sppy.wxs):
/// `%LOCALAPPDATA%\Programs\sppy\sppy.exe`. Windows paths ignore case.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_installed_copy(exe: &Path, local_app_data: &Path) -> bool {
    let expected = local_app_data.join("Programs").join("sppy").join("sppy.exe");
    let key = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
    key(exe) == key(&expected)
}

/// The PowerShell script that waits for this app (process `pid`) to quit, installs `msi`
/// with a progress bar and no questions, and starts `exe` again, updated or not.
#[cfg_attr(not(windows), allow(dead_code))]
fn script(pid: u32, msi: &Path, exe: &Path, log: &Path) -> String {
    let quote = |p: &Path| {
        let mut quoted = String::from("'");
        for c in p.to_string_lossy().chars() {
            quoted.push(c);
            // Any of these ends a single-quoted PowerShell string, unless it is there twice.
            if matches!(c, '\'' | '\u{2018}'..='\u{201B}') {
                quoted.push(c);
            }
        }
        quoted + "'"
    };
    format!(
        "Wait-Process -Id {pid} -ErrorAction SilentlyContinue\n\
         $arguments = '/i \"{{0}}\" /passive /norestart /l*v \"{{1}}\"' -f {msi}, {log}\n\
         Start-Process msiexec.exe -ArgumentList $arguments -Wait\n\
         Start-Process -FilePath {exe}\n",
        msi = quote(msi),
        log = quote(log),
        exe = quote(exe),
    )
}

#[cfg(windows)]
mod windows {
    use std::os::windows::process::CommandExt;
    use std::path::Path;

    use base64::Engine;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// The installer's log goes next to it, replaced with the next download.
    pub fn launch(msi: &Path, exe: &Path) -> std::io::Result<()> {
        let script = super::script(std::process::id(), msi, exe, &msi.with_extension("log"));
        // -EncodedCommand takes UTF-16LE in base64: no quoting of paths on a command line.
        let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
        std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden"])
            .args(["-EncodedCommand", &encoded])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_installed_copy_updates_itself() {
        let local = Path::new(r"C:\Users\Ann\AppData\Local");
        let installed = Path::new(r"C:\Users\Ann\AppData\Local\Programs\sppy\sppy.exe");
        assert!(is_installed_copy(installed, local));
        assert!(is_installed_copy(
            Path::new(r"c:\users\ann\appdata\local\PROGRAMS\SPPY\SPPY.EXE"),
            local
        ));
        assert!(!is_installed_copy(Path::new(r"C:\Users\Ann\Downloads\sppy\sppy.exe"), local));
        assert!(!is_installed_copy(
            Path::new(r"C:\Users\Ann\AppData\Local\Programs\sppy\x.exe"),
            local
        ));
    }

    #[test]
    fn the_script_quotes_paths() {
        let s = script(
            42,
            Path::new(
                r"C:\Users\O'Brien\AppData\Local\sppy\cache\update\sppy-v1.0.0-windows-x86_64.msi",
            ),
            Path::new(r"C:\Users\O'Brien\AppData\Local\Programs\sppy\sppy.exe"),
            Path::new(r"C:\Users\O'Brien\log.txt"),
        );
        assert!(s.starts_with("Wait-Process -Id 42 "), "{s}");
        assert!(s.contains(r"-f 'C:\Users\O''Brien\AppData\Local\sppy\cache\update\sppy-v1.0.0-windows-x86_64.msi', 'C:\Users\O''Brien\log.txt'"), "{s}");
        assert!(s.contains(r#"'/i "{0}" /passive /norestart /l*v "{1}"'"#), "{s}");
        assert!(
            s.contains(
                r"Start-Process -FilePath 'C:\Users\O''Brien\AppData\Local\Programs\sppy\sppy.exe'"
            ),
            "{s}"
        );
    }

    /// PowerShell takes typographic quotes for plain ones.
    #[test]
    fn a_typographic_quote_does_not_end_a_path() {
        let path = Path::new("C:\\Users\\O\u{2019}Brien \u{2018}\u{201A}\u{201B}\\sppy.exe");
        let s = script(42, path, path, path);
        let quoted = "'C:\\Users\\O\u{2019}\u{2019}Brien \
                      \u{2018}\u{2018}\u{201A}\u{201A}\u{201B}\u{201B}\\sppy.exe'";
        assert_eq!(s.matches(quoted).count(), 3, "{s}");
    }
}

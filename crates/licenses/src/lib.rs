//! The licenses of the libraries built into sppy and sppy-server. Most of them (MIT, BSD,
//! Apache) ask every copy of a program to carry their text, so the programs carry it
//! inside: `sppy show-licenses`, `sppy-server show-licenses` and Settings → About.
//!
//! The build script collects the texts on every build from the packages cargo builds in,
//! so the list follows `Cargo.lock` by itself. They are packed (sppy's 860 KB of text,
//! mostly the same licenses over and over, take 66 KB) and unpacked on first use.

use std::io::{IsTerminal, Write};
use std::sync::OnceLock;

/// A library built into a program.
#[derive(Debug)]
pub struct Library {
    pub name: &'static str,
    pub version: &'static str,
    /// The SPDX expression of its manifest, e.g. `MIT OR Apache-2.0`.
    pub license: &'static str,
    pub repository: Option<&'static str>,
    /// Its license files: (file name, index into the texts).
    files: &'static [(&'static str, usize)],
}

/// The libraries of one program and their license texts.
pub struct Licenses {
    program: &'static str,
    libraries: &'static [Library],
    /// Byte ranges of the texts in the unpacked string.
    ranges: &'static [(usize, usize)],
    packed: &'static [u8],
    unpacked: OnceLock<String>,
}

impl Licenses {
    const fn new(
        program: &'static str,
        libraries: &'static [Library],
        ranges: &'static [(usize, usize)],
        packed: &'static [u8],
    ) -> Self {
        Self { program, libraries, ranges, packed, unpacked: OnceLock::new() }
    }

    /// Sorted by name.
    pub fn libraries(&self) -> &'static [Library] {
        self.libraries
    }

    /// The license files of `library` (one of [`Self::libraries`]): (file name, text).
    pub fn files<'a>(&'a self, library: &Library) -> impl Iterator<Item = (&'static str, &'a str)> {
        library.files.iter().map(|(name, index)| (*name, self.text(*index)))
    }

    fn text(&self, index: usize) -> &str {
        let (start, end) = self.ranges[index];
        &self.unpacked()[start..end]
    }

    fn unpacked(&self) -> &str {
        self.unpacked.get_or_init(|| {
            let bytes = miniz_oxide::inflate::decompress_to_vec(self.packed)
                .expect("the build script packed the texts with deflate");
            String::from_utf8(bytes).expect("the build script packed UTF-8 text")
        })
    }

    /// The whole list as plain text: the libraries, then every distinct text once, headed
    /// by the libraries whose files it is.
    pub fn document(&self) -> String {
        let program = self.program;
        let mut doc = format!(
            "Third-party software in {program}\n\n\
             {program} is built with the {} libraries below. Their license files follow:\n\
             each text once, under the libraries that carry it.\n\n",
            self.libraries.len()
        );
        let mut users: Vec<Vec<String>> = vec![Vec::new(); self.ranges.len()];
        for library in self.libraries {
            let repository = library.repository.unwrap_or("");
            doc.push_str(&format!(
                "- {} {} ({}) {repository}\n",
                library.name, library.version, library.license
            ));
            for (file, index) in library.files {
                users[*index].push(format!("{} {}: {file}", library.name, library.version));
            }
        }
        let rule = "=".repeat(80);
        for (index, users) in users.iter().enumerate() {
            doc.push_str(&format!("\n{rule}\n{}\n{rule}\n\n", users.join("\n")));
            doc.push_str(self.text(index));
        }
        doc
    }
}

include!(concat!(env!("OUT_DIR"), "/licenses.rs"));

/// The build script's check of license expressions, tested here.
#[cfg(test)]
#[path = "../spdx.rs"]
mod spdx;

/// Prints `text`: through a pager (`$PAGER`, else `less` or Windows' `more`) when `page`
/// is set and the output is a terminal, else straight out. Output closed early (`| head`,
/// or the pager quit) is not an error.
pub fn show(text: &str, page: bool) -> std::io::Result<()> {
    let result = if page && std::io::stdout().is_terminal() {
        match spawn_pager() {
            Some(mut pager) => {
                let written = pager.stdin.take().map(|mut s| s.write_all(text.as_bytes()));
                pager.wait()?;
                written.unwrap_or(Ok(()))
            }
            None => std::io::stdout().lock().write_all(text.as_bytes()),
        }
    } else {
        std::io::stdout().lock().write_all(text.as_bytes())
    };
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}

fn spawn_pager() -> Option<std::process::Child> {
    let configured = std::env::var("PAGER").ok().filter(|p| !p.trim().is_empty());
    let line = configured.unwrap_or_else(|| if cfg!(windows) { "more" } else { "less" }.into());
    let mut words = line.split_whitespace();
    let mut command = std::process::Command::new(words.next()?);
    command.args(words).stdin(std::process::Stdio::piped());
    if std::env::var_os("LESS").is_none() {
        // As git does: quit at once if it fits a screen, keep the text on screen after.
        command.env("LESS", "FRX");
    }
    command.spawn().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(licenses: &Licenses) -> Vec<&'static str> {
        licenses.libraries().iter().map(|l| l.name).collect()
    }

    #[test]
    fn each_program_lists_the_libraries_inside_it() {
        let app = names(&APP);
        for name in ["egui", "eframe", "tokio", "rustls", "aws-lc-sys", "serde"] {
            assert!(app.contains(&name), "sppy: {name} missing");
        }
        let server = names(&SERVER);
        for name in ["axum", "tokio", "rustls", "clap"] {
            assert!(server.contains(&name), "sppy-server: {name} missing");
        }
        assert!(!server.contains(&"egui"), "the server has no window");
        for ours in ["sppy-common", "sppy-app", "sppy-server"] {
            assert!(!app.contains(&ours) && !server.contains(&ours), "{ours} is not third-party");
        }
    }

    /// Found where cargo-about missed it: an optional dependency for Linux only, turned
    /// on by a feature.
    #[cfg(target_os = "linux")]
    #[test]
    fn optional_platform_dependencies_are_listed() {
        assert!(names(&APP).contains(&"yeslogic-fontconfig-sys"));
    }

    #[test]
    fn every_library_carries_a_license_text() {
        for licenses in [&APP, &SERVER] {
            for library in licenses.libraries() {
                let files: Vec<_> = licenses.files(library).collect();
                // Some files only name the licenses (typenum's LICENSE: "MIT OR
                // Apache-2.0"), but next to a full text.
                let longest = files.iter().map(|(_, text)| text.len()).max().unwrap_or(0);
                assert!(longest > 500, "{} has no license text: {files:?}", library.name);
                for (file, text) in files {
                    assert!(!text.trim().is_empty(), "{} {file} is empty", library.name);
                    assert!(!text.contains('\r'), "{} {file}: CR line ends", library.name);
                }
            }
        }
    }

    #[test]
    fn the_document_names_every_library_and_holds_the_texts() {
        let doc = SERVER.document();
        assert!(doc.starts_with("Third-party software in sppy-server\n"), "{}", &doc[..200]);
        for library in SERVER.libraries() {
            assert!(doc.contains(&format!("- {} {} (", library.name, library.version)));
        }
        assert!(doc.contains("Permission is hereby granted"), "the MIT text");
        assert!(doc.contains("TERMS AND CONDITIONS FOR USE"), "the Apache text");
    }
}

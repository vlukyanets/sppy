//! Collects the license files of every library built into sppy and sppy-server, for the
//! target being built, and packs them into the crate (see `src/lib.rs`).
//!
//! The libraries are what `cargo tree` says goes into each program; their folders and
//! `license` fields come from `cargo metadata`. Both run offline, and `cargo metadata`
//! looks at every package of the workspace, also those this build does not compile: they
//! must have been downloaded first (`cargo fetch --locked`).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

mod spdx;

/// The programs: their package, the static they become and their name.
const PROGRAMS: [(&str, &str, &str); 2] =
    [("sppy-app", "APP", "sppy"), ("sppy-server-cli", "SERVER", "sppy-server")];

fn main() {
    let manifest_dir = PathBuf::from(env("CARGO_MANIFEST_DIR"));
    let root = manifest_dir.join("../..").canonicalize().expect("the workspace folder");
    let out = PathBuf::from(env("OUT_DIR"));
    let target = env("TARGET");
    let fallback = manifest_dir.join("fallback");

    let metadata = cargo_metadata(&root, &target);
    let packages = metadata["packages"].as_array().expect("cargo metadata: packages");
    let members: Vec<&str> = metadata["workspace_members"]
        .as_array()
        .expect("cargo metadata: workspace_members")
        .iter()
        .filter_map(Value::as_str)
        .collect();

    // A changed dependency, version or feature anywhere in the workspace may change the
    // libraries of a program.
    println!("cargo::rerun-if-changed={}", root.join("Cargo.lock").display());
    println!("cargo::rerun-if-changed={}", root.join("Cargo.toml").display());
    println!("cargo::rerun-if-changed={}", fallback.display());
    for package in packages.iter().filter(|p| members.contains(&str_of(p, "id"))) {
        println!("cargo::rerun-if-changed={}", str_of(package, "manifest_path"));
    }

    let mut code = String::new();
    for (package, name, program) in PROGRAMS {
        let libraries = libraries_of(&root, &target, package, packages, &members);
        check_licenses(&libraries);
        let texts = collect(&libraries, &fallback);
        let packed = miniz_oxide::deflate::compress_to_vec(texts.blob.as_bytes(), 10);
        let file = format!("{}.deflate", program);
        std::fs::write(out.join(&file), packed).expect("write the packed licenses");
        write_static(&mut code, name, program, &libraries, &texts, &file);
    }
    std::fs::write(out.join("licenses.rs"), code).expect("write licenses.rs");
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("cargo sets {name} for build scripts"))
}

fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn cargo(root: &Path, args: &[&str]) -> String {
    let output = Command::new(env("CARGO"))
        .args(args)
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        // The build has resolved and downloaded everything already: never touch the lock
        // file or the network from inside it.
        .arg("--frozen")
        .output()
        .expect("run cargo");
    if !output.status.success() {
        panic!(
            "cargo {args:?} failed:\n{}\nRun `cargo fetch --locked` before building: this \
             build looks at every package offline.",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8(output.stdout).expect("cargo prints UTF-8")
}

fn cargo_metadata(root: &Path, target: &str) -> Value {
    let json = cargo(root, &["metadata", "--format-version", "1", "--filter-platform", target]);
    serde_json::from_str(&json).expect("cargo metadata prints JSON")
}

/// One library built into a program.
struct Library<'a> {
    name: &'a str,
    version: &'a str,
    license: &'a str,
    repository: Option<&'a str>,
    authors: Vec<&'a str>,
    folder: PathBuf,
    license_file: Option<PathBuf>,
}

/// The libraries `cargo tree` puts into `package` on `target`, by name; the workspace's
/// own crates are not among them.
fn libraries_of<'a>(
    root: &Path,
    target: &str,
    package: &str,
    packages: &'a [Value],
    members: &[&str],
) -> Vec<Library<'a>> {
    let tree = cargo(
        root,
        &["tree", "-p", package, "-e", "normal", "--target", target, "--prefix", "none"],
    );
    let mut found = BTreeMap::new();
    for line in tree.lines() {
        // `name v1.2.3`, possibly followed by its source and ` (*)`.
        let mut words = line.split_whitespace();
        let (Some(name), Some(version)) = (words.next(), words.next()) else { continue };
        let version = version.strip_prefix('v').unwrap_or(version);
        let mut matching = packages
            .iter()
            .filter(|p| str_of(p, "name") == name && str_of(p, "version") == version);
        let Some(p) = matching.next() else {
            panic!("cargo tree names {name} {version}, which cargo metadata does not know")
        };
        assert!(matching.next().is_none(), "two packages {name} {version}: tell them apart");
        if members.contains(&str_of(p, "id")) {
            continue;
        }
        let manifest = Path::new(str_of(p, "manifest_path"));
        let folder = manifest.parent().expect("a manifest is in a folder").to_path_buf();
        let license_file = p["license_file"].as_str().map(|f| folder.join(f));
        found.insert(
            (name, version),
            Library {
                name: str_of(p, "name"),
                version: str_of(p, "version"),
                license: str_of(p, "license"),
                repository: p["repository"].as_str(),
                authors: p["authors"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default(),
                folder,
                license_file,
            },
        );
    }
    found.into_values().collect()
}

/// Stops the build at a library under a license sppy does not accept (see
/// [`spdx::ACCEPTED`]), before it ships in a release.
fn check_licenses(libraries: &[Library]) {
    for library in libraries {
        let (name, version, license) = (library.name, library.version, library.license);
        match spdx::accepted(license) {
            Ok(true) => {}
            Ok(false) => panic!(
                "{name} {version} is under {license}, which sppy does not accept: drop the \
                 library, or decide about that license first (crates/licenses/spdx.rs)"
            ),
            Err(e) if license.is_empty() => panic!(
                "{name} {version} names no license in its manifest ({e}): read its license \
                 files before anything else"
            ),
            Err(e) => panic!("{name} {version}: cannot read its license {license:?}: {e}"),
        }
    }
}

/// Whether a file is a license or notice text, by its name.
fn is_license_file(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let named = ["LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE"]
        .iter()
        .any(|prefix| upper.starts_with(prefix))
        || upper.contains("LICENSE")
        || upper.contains("LICENCE");
    // Not code that deals with licenses (`license.rs`).
    let code = upper.rsplit_once('.').is_some_and(|(_, extension)| {
        ["RS", "TOML", "JSON", "YML", "YAML", "PY", "SH", "C", "H", "CC", "CPP", "JS", "HTML"]
            .contains(&extension)
    });
    named && !code
}

/// Folders of a package that do not go into a program.
const NOT_BUILT_IN: [&str; 6] = ["tests", "test", "benches", "examples", "fuzz", "target"];

/// License texts a library ships under other names: (library, the licenses of its
/// `license` field they are, the files).
const MORE_FILES: [(&str, &[&str], &[&str]); 1] = [(
    "epaint_default_fonts",
    &["OFL-1.1", "Ubuntu-font-1.0"],
    &["fonts/OFL.txt", "fonts/UFL.txt", "fonts/Hack-Regular.txt", "fonts/egui-icons.txt"],
)];

/// License files under `folder`, with their paths relative to `top`.
fn find_license_files(top: &Path, folder: &Path, found: &mut BTreeMap<String, PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !NOT_BUILT_IN.contains(&name.as_str()) && !name.starts_with('.') {
                find_license_files(top, &path, found);
            }
        } else if is_license_file(&name) {
            found.insert(relative(top, &path), path);
        }
    }
}

fn relative(top: &Path, path: &Path) -> String {
    path.strip_prefix(top).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

/// The license texts of a library, (file name, text): every license file in its folders
/// (the libraries some carry inside have their own), the `license-file` of its manifest
/// and [`MORE_FILES`]. When none of them is in its top folder, it gets the standard text
/// of each license it names from `fallback/<SPDX id>.txt`, the MIT one with its authors.
fn license_texts(library: &Library, fallback: &Path) -> Vec<(String, String)> {
    let top = &library.folder;
    let mut files = BTreeMap::new();
    find_license_files(top, top, &mut files);
    if let Some(file) = &library.license_file {
        files.insert(relative(top, file), file.clone());
    }
    let mut covered: &[&str] = &[];
    for (name, licenses, more) in MORE_FILES {
        if library.name == name {
            covered = licenses;
            for file in more {
                let path = top.join(file);
                assert!(path.is_file(), "{name} no longer has {file}: update MORE_FILES");
                files.insert(file.to_string(), path);
            }
        }
    }
    let has_own = files.keys().any(|name| !name.contains('/'))
        || library.license_file.is_some()
        || files.keys().any(|name| name.starts_with("LICENSES/"));
    let mut texts: Vec<(String, String)> =
        files.into_iter().map(|(name, path)| (name, read(&path))).collect();
    if has_own {
        return texts;
    }
    let ids = spdx::ids(library.license);
    assert!(
        !ids.is_empty(),
        "{} {} has neither license files nor a license field",
        library.name,
        library.version
    );
    for id in ids.into_iter().filter(|id| !covered.contains(&id.as_str())) {
        let path = fallback.join(format!("{id}.txt"));
        assert!(
            path.is_file(),
            "{} {} ships no license file: add the standard text of {id} as {}",
            library.name,
            library.version,
            path.display()
        );
        let text = read(&path).replace("<copyright holders>", &holders(&library.authors));
        texts.push((format!("{id} (standard text)"), text));
    }
    texts
}

/// The authors of a package without their e-mail addresses.
fn holders(authors: &[&str]) -> String {
    let names: Vec<&str> =
        authors.iter().map(|a| a.split('<').next().unwrap_or(a).trim()).collect();
    if names.is_empty() { "the authors".to_string() } else { names.join(", ") }
}

fn read(path: &Path) -> String {
    let bytes =
        std::fs::read(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    normalize(&String::from_utf8_lossy(&bytes))
}

/// A library's files as (file name, index of the text).
type Files = Vec<(String, usize)>;

/// The texts of all libraries: every distinct text once, in one string. The files of each
/// library point to texts by index, and each text is a byte range of the string.
struct Texts {
    files: Vec<Files>,
    ranges: Vec<(usize, usize)>,
    blob: String,
}

fn collect(libraries: &[Library], fallback: &Path) -> Texts {
    let mut distinct: Vec<String> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut files: Vec<Files> = Vec::new();
    for library in libraries {
        let mut own = Vec::new();
        for (name, text) in license_texts(library, fallback) {
            let index = *seen.entry(text.clone()).or_insert_with(|| {
                distinct.push(text);
                distinct.len() - 1
            });
            own.push((name, index));
        }
        files.push(own);
    }
    // Deflate finds repeats only within 32 KiB: put the texts of one license side by side
    // (sorted without their copyright lines). For sppy that packs 860 KB into 66 KB
    // instead of 92.
    let mut order: Vec<usize> = (0..distinct.len()).collect();
    order.sort_by_cached_key(|&i| without_copyright(&distinct[i]));
    let mut position = vec![0; distinct.len()];
    let mut texts = Texts { files: Vec::new(), ranges: Vec::new(), blob: String::new() };
    for (new, &old) in order.iter().enumerate() {
        position[old] = new;
        let start = texts.blob.len();
        texts.blob.push_str(&distinct[old]);
        texts.ranges.push((start, texts.blob.len()));
    }
    texts.files = files
        .into_iter()
        .map(|own| own.into_iter().map(|(name, i)| (name, position[i])).collect())
        .collect();
    texts
}

fn without_copyright(text: &str) -> String {
    let lines = text.lines().map(str::trim).filter(|l| !l.to_lowercase().starts_with("copyright"));
    lines.collect::<Vec<_>>().join("\n")
}

/// LF line ends, no trailing spaces, one final newline: the same text from any checkout.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.trim_start_matches('\u{feff}').lines() {
        out.push_str(line.trim_end());
        out.push('\n');
    }
    let trimmed = out.trim_matches('\n');
    format!("{trimmed}\n")
}

fn write_static(
    code: &mut String,
    name: &str,
    program: &str,
    libraries: &[Library],
    texts: &Texts,
    file: &str,
) {
    code.push_str(&format!("/// The libraries built into {program}.\n"));
    code.push_str(&format!("pub static {name}: Licenses = Licenses::new({program:?}, &[\n"));
    for (library, files) in libraries.iter().zip(&texts.files) {
        let files: Vec<String> =
            files.iter().map(|(name, index)| format!("({name:?}, {index})")).collect();
        code.push_str(&format!(
            "    Library {{ name: {:?}, version: {:?}, license: {:?}, repository: {:?}, files: &[{}] }},\n",
            library.name,
            library.version,
            library.license,
            library.repository,
            files.join(", ")
        ));
    }
    code.push_str(&format!(
        "], &{:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{file}\")));\n",
        texts.ranges
    ));
}

//! Recursive scan of media folders.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sppy_common::config::MediaRoot;
use sppy_common::media::{is_subtitle, is_video};
use sppy_common::natural::natural_cmp;
use sppy_proto::{FileId, Fingerprint, LibraryNode, Subtitle};

use super::{FingerprintCache, LibraryKey, OutsideLinks, SharedPlaces};
use crate::room::FileInfo;

const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone)]
pub struct LibraryFile {
    pub file_id: FileId,
    /// The path of the shared folder it was found in.
    pub root: PathBuf,
    pub rel_path: PathBuf,
    pub abs_path: PathBuf,
    pub size: u64,
    pub mtime: SystemTime,
    /// File name without extension.
    pub title: String,
    pub subtitles: Vec<(Subtitle, PathBuf)>,
    /// VobSub: subtitle index of an `.idx` → its `.sub` data file.
    pub subtitle_companions: HashMap<u32, PathBuf>,
    pub fingerprint: Option<Fingerprint>,
    /// From the container header (see [`sppy_common::duration`]).
    pub duration_ms: Option<u64>,
}

/// All media files of the configured roots.
#[derive(Debug, Clone, Default)]
pub struct Library {
    roots: Vec<MediaRoot>,
    files: Vec<LibraryFile>,
    index: HashMap<FileId, usize>,
    places: SharedPlaces,
}

/// First 16 hex chars of `blake3` keyed with `key` of `root_path + "\0" + relative_path`,
/// with `/` separators. The folder's path, not its name: a folder renamed keeps its ids.
pub fn file_id(key: &LibraryKey, root_path: &Path, rel_path: &Path) -> FileId {
    let rel = rel_path.to_string_lossy().replace('\\', "/");
    let input = format!("{}\0{rel}", root_path.to_string_lossy());
    let hash = blake3::keyed_hash(&key.0, input.as_bytes());
    FileId(hash.to_hex()[..16].to_owned())
}

fn hidden(name: &str) -> bool {
    name.starts_with('.')
}

impl Library {
    /// [`Library::scan_links`] without the links that lead out of the shared folders.
    pub fn scan(key: &LibraryKey, roots: &[MediaRoot]) -> Library {
        Library::scan_links(key, roots, OutsideLinks::LeftOut)
    }

    pub fn scan_links(key: &LibraryKey, roots: &[MediaRoot], links: OutsideLinks) -> Library {
        let places = SharedPlaces::new(roots, links);
        let mut lib = Library { roots: roots.to_vec(), places, ..Library::default() };
        for root in roots {
            if !root.path.is_dir() {
                tracing::warn!("media folder {} is not a directory, skipping", root.path.display());
                continue;
            }
            let mut found = Vec::new();
            let mut visited = std::collections::HashSet::new();
            walk(key, root, &lib.places, &root.path, Path::new(""), 0, &mut visited, &mut found);
            found.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
            lib.files.extend(found);
        }
        lib.index = lib.files.iter().enumerate().map(|(i, f)| (f.file_id.clone(), i)).collect();
        lib
    }

    /// Before a scan of `roots` is done: leaves out the files of the folders no longer
    /// among them, and gives the folders still there their new names. Returns whether
    /// anything changed.
    pub fn keep_roots(&mut self, roots: &[MediaRoot]) -> bool {
        let kept: Vec<MediaRoot> =
            roots.iter().filter(|n| self.roots.iter().any(|r| r.path == n.path)).cloned().collect();
        let files = self.files.len();
        self.files.retain(|f| kept.iter().any(|r| r.path == f.root));
        self.index = self.files.iter().enumerate().map(|(i, f)| (f.file_id.clone(), i)).collect();
        let changed = kept != self.roots || files != self.files.len();
        self.places.keep(&kept);
        self.roots = kept;
        changed
    }

    /// Where its files may be opened.
    pub fn shared_places(&self) -> &SharedPlaces {
        &self.places
    }

    pub fn files(&self) -> impl Iterator<Item = &LibraryFile> {
        self.files.iter()
    }

    pub fn get(&self, id: &FileId) -> Option<&LibraryFile> {
        self.index.get(id).map(|i| &self.files[*i])
    }

    pub fn file_infos(&self) -> Vec<FileInfo> {
        self.files
            .iter()
            .map(|f| FileInfo {
                file_id: f.file_id.clone(),
                title: f.title.clone(),
                fingerprint: f.fingerprint.clone(),
                duration_ms: f.duration_ms,
                subtitles: f.subtitles.iter().map(|(s, _)| s.clone()).collect(),
            })
            .collect()
    }

    /// Fill in fingerprints and durations, from the cache or by reading the files. Returns
    /// how many files were read.
    pub fn fill_metadata(&mut self, cache: &mut FingerprintCache) -> usize {
        let mut read = 0;
        for f in self.files.iter_mut().filter(|f| f.fingerprint.is_none()) {
            let mut touched = false;
            match cache.get(&f.abs_path, f.size, f.mtime) {
                Some(fp) => f.fingerprint = Some(fp.clone()),
                None => match sppy_common::media::fingerprint(&f.abs_path) {
                    Ok(fp) => {
                        cache.insert(&f.abs_path, f.size, f.mtime, fp.clone());
                        f.fingerprint = Some(fp);
                        touched = true;
                    }
                    Err(e) => {
                        tracing::warn!("cannot fingerprint {}: {e}", f.abs_path.display());
                        continue;
                    }
                },
            }
            f.duration_ms = match cache.duration(&f.abs_path, f.size, f.mtime) {
                Some(d) => d,
                None => {
                    let d = sppy_common::duration::duration_ms(&f.abs_path);
                    cache.set_duration(&f.abs_path, d);
                    touched = true;
                    d
                }
            };
            read += usize::from(touched);
        }
        read
    }

    /// Folder tree per root: directories first, then files, by name (case-insensitive).
    pub fn tree(&self) -> Vec<LibraryNode> {
        #[derive(Default)]
        struct Dir<'a> {
            dirs: BTreeMap<String, (String, Dir<'a>)>,
            files: Vec<&'a LibraryFile>,
        }
        fn insert<'a>(dir: &mut Dir<'a>, comps: &[String], f: &'a LibraryFile) {
            match comps {
                [] | [_] => dir.files.push(f),
                [first, rest @ ..] => {
                    let entry = dir
                        .dirs
                        .entry(first.to_lowercase())
                        .or_insert_with(|| (first.clone(), Dir::default()));
                    insert(&mut entry.1, rest, f);
                }
            }
        }
        fn build(name: String, dir: Dir<'_>) -> LibraryNode {
            let mut dirs: Vec<(String, Dir<'_>)> = dir.dirs.into_values().collect();
            dirs.sort_by(|a, b| natural_cmp(&a.0, &b.0));
            let mut children: Vec<LibraryNode> =
                dirs.into_iter().map(|(n, d)| build(n, d)).collect();
            let mut files = dir.files;
            let file_name = |f: &LibraryFile| {
                f.rel_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            };
            files.sort_by(|a, b| natural_cmp(&file_name(a), &file_name(b)));
            children.extend(files.into_iter().map(|f| {
                LibraryNode::File {
                    file_id: f.file_id.clone(),
                    name: f
                        .rel_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    size: f.size,
                    fingerprint: f.fingerprint.clone(),
                    subtitles: f.subtitles.iter().map(|(s, _)| s.clone()).collect(),
                }
            }));
            LibraryNode::Dir { name, children }
        }
        self.roots
            .iter()
            .map(|root| {
                let mut top = Dir::default();
                for f in self.files.iter().filter(|f| f.root == root.path) {
                    let comps: Vec<String> = f
                        .rel_path
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect();
                    insert(&mut top, &comps, f);
                }
                build(root.name.clone(), top)
            })
            .collect()
    }
}

/// Subtitle folders next to videos: `Subs/`, `Subtitles/`, `Sub/` (any case).
const SUBTITLE_DIRS: &[&str] = &["subs", "subtitles", "sub"];

/// Lowercase; every run of non-alphanumeric characters becomes one `.`.
/// `Movie (2019) [EN]` → `movie.2019.en`, so differently punctuated names still match.
pub(crate) fn normalize_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut sep = false;
    for c in name.chars() {
        if c.is_alphanumeric() {
            if sep && !out.is_empty() {
                out.push('.');
            }
            sep = false;
            out.extend(c.to_lowercase());
        } else {
            sep = true;
        }
    }
    out
}

/// Stable subtitle id: the first 32 bits of `blake3(path relative to the media root)`.
fn subtitle_index(root: &Path, path: &Path) -> u32 {
    let rel = path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
    let h = blake3::hash(rel.as_bytes());
    u32::from_le_bytes(h.as_bytes()[..4].try_into().expect("4 bytes"))
}

fn stem_of(name: &str) -> String {
    Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A subtitle file found for the videos of one folder.
struct SubCandidate {
    path: PathBuf,
    /// Normalized file stem.
    stem: String,
    /// From `Subs/<video name>/`: belongs to that (normalized) video name whatever its own name.
    video: Option<String>,
}

/// Whether a scan passes `entry` by: a link out of the shared folders. The log says so.
fn leads_out(places: &SharedPlaces, entry: &fs::DirEntry) -> bool {
    let out = entry.file_type().is_ok_and(|t| t.is_symlink()) && !places.holds(&entry.path());
    if out {
        tracing::warn!(
            "{} is a link out of the shared folders, skipping (allow_outside_links = true \
             in the config shares such links)",
            entry.path().display()
        );
    }
    out
}

fn subtitle_files(places: &SharedPlaces, dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    rd.flatten()
        .filter(|e| !hidden(&e.file_name().to_string_lossy()))
        .filter(|e| e.path().is_file() && is_subtitle(&e.path()) && !leads_out(places, e))
        .map(|e| e.path())
        .collect()
}

/// Subtitles of a `Subs/` folder: loose files, and `Subs/<video name>/` folders.
fn collect_subs_dir(places: &SharedPlaces, subs_dir: &Path, out: &mut Vec<SubCandidate>) {
    for path in subtitle_files(places, subs_dir) {
        let stem =
            normalize_name(&stem_of(&path.file_name().unwrap_or_default().to_string_lossy()));
        out.push(SubCandidate { path, stem, video: None });
    }
    let Ok(rd) = fs::read_dir(subs_dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() || leads_out(places, &e) {
            continue;
        }
        let video = normalize_name(&e.file_name().to_string_lossy());
        for path in subtitle_files(places, &p) {
            let stem =
                normalize_name(&stem_of(&path.file_name().unwrap_or_default().to_string_lossy()));
            out.push(SubCandidate { path, stem, video: Some(video.clone()) });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn walk(
    key: &LibraryKey,
    root: &MediaRoot,
    places: &SharedPlaces,
    dir: &Path,
    rel: &Path,
    depth: usize,
    visited: &mut std::collections::HashSet<PathBuf>,
    out: &mut Vec<LibraryFile>,
) {
    // Symlinked directories may form loops: visit each real directory once.
    if !visited.insert(fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())) {
        return;
    }
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!("cannot read {}: {e}", dir.display());
            return;
        }
    };
    let mut videos = Vec::new();
    let mut subs = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if hidden(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else { continue };
        if !(meta.is_dir() || is_video(&path) || is_subtitle(&path)) || leads_out(places, &entry) {
            continue;
        }
        if meta.is_dir() {
            if SUBTITLE_DIRS.contains(&name.to_lowercase().as_str()) {
                collect_subs_dir(places, &path, &mut subs);
            }
            if depth < MAX_DEPTH {
                walk(key, root, places, &path, &rel.join(&name), depth + 1, visited, out);
            }
        } else if !meta.is_file() {
            // A named pipe or a device: whoever opened it could wait for ever.
        } else if is_video(&path) {
            videos.push((name, path, meta));
        } else if is_subtitle(&path) {
            subs.push(SubCandidate { stem: normalize_name(&stem_of(&name)), path, video: None });
        }
    }
    subs.sort_by(|a, b| a.path.cmp(&b.path));
    // VobSub: `X.sub` next to `X.idx` is the idx's data file, not a subtitle of its own.
    let ext_is = |p: &Path, e: &str| p.extension().is_some_and(|x| x.eq_ignore_ascii_case(e));
    let idx_paths: Vec<PathBuf> =
        subs.iter().filter(|c| ext_is(&c.path, "idx")).map(|c| c.path.clone()).collect();
    let companion_of = |idx: &Path| {
        subs.iter()
            .find(|c| {
                ext_is(&c.path, "sub")
                    && c.path.parent() == idx.parent()
                    && c.path.file_stem() == idx.file_stem()
            })
            .map(|c| c.path.clone())
    };
    let companions: HashMap<PathBuf, PathBuf> =
        idx_paths.iter().filter_map(|i| companion_of(i).map(|c| (i.clone(), c))).collect();
    let paired: std::collections::HashSet<PathBuf> = companions.values().cloned().collect();
    subs.retain(|c| !paired.contains(&c.path));
    let video_stems: Vec<String> =
        videos.iter().map(|(name, _, _)| normalize_name(&stem_of(name))).collect();
    // A subtitle belongs to the video whose normalized name it equals or starts with
    // (followed by a separator); the longest such name wins, so `Movie.2019.srt` goes to
    // `Movie.2019.mkv` rather than to `Movie.mkv` with label "2019". Copies of one film
    // (`Movie.mkv` and `Movie.mp4`) all get it.
    let mut per_video: Vec<Vec<(Option<String>, PathBuf)>> = vec![Vec::new(); videos.len()];
    for sub in subs {
        if let Some(target) = &sub.video {
            let label = Some(sub.stem).filter(|s| !s.is_empty());
            for (matched, _) in per_video.iter_mut().zip(&video_stems).filter(|(_, v)| *v == target)
            {
                matched.push((label.clone(), sub.path.clone()));
            }
            continue;
        }
        let best = video_stems
            .iter()
            .filter(|v| {
                !v.is_empty() && (sub.stem == **v || sub.stem.starts_with(&format!("{v}.")))
            })
            .max_by_key(|v| v.len());
        let Some(best) = best else { continue };
        let label = sub.stem.get(best.len() + 1..).filter(|l| !l.is_empty()).map(str::to_owned);
        for (matched, _) in per_video.iter_mut().zip(&video_stems).filter(|(_, v)| *v == best) {
            matched.push((label.clone(), sub.path.clone()));
        }
    }
    for ((name, path, meta), matched) in videos.into_iter().zip(per_video) {
        let mut subtitle_companions = HashMap::new();
        let subtitles: Vec<(Subtitle, PathBuf)> = matched
            .into_iter()
            .map(|(label, sub_path)| {
                let ext = sub_path
                    .extension()
                    .map(|e| e.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let index = subtitle_index(&root.path, &sub_path);
                if let Some(companion) = companions.get(&sub_path) {
                    subtitle_companions.insert(index, companion.clone());
                }
                (Subtitle { index, label, ext }, sub_path)
            })
            .collect();
        let rel_path = rel.join(&name);
        out.push(LibraryFile {
            file_id: file_id(key, &root.path, &rel_path),
            root: root.path.clone(),
            abs_path: path,
            size: meta.len(),
            mtime: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            title: stem_of(&name),
            subtitles,
            subtitle_companions,
            fingerprint: None,
            duration_ms: None,
            rel_path,
        });
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;

    fn touch(root: &Path, rel: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, rel.as_bytes()).unwrap();
    }

    fn files(lib: &Library) -> Vec<String> {
        let mut v: Vec<String> =
            lib.files().map(|f| f.rel_path.to_string_lossy().replace('\\', "/")).collect();
        v.sort();
        v
    }

    fn roots(dir: &Path) -> Vec<MediaRoot> {
        vec![MediaRoot { name: "Movies".into(), path: dir.to_path_buf() }]
    }

    #[test]
    fn scans_videos_recursively_ignores_others() {
        let dir = tempfile::tempdir().unwrap();
        touch(dir.path(), "a.mkv");
        touch(dir.path(), "deep/er/b.MP4");
        touch(dir.path(), "notes.txt");
        touch(dir.path(), ".hidden.mkv");
        touch(dir.path(), ".cache/c.mkv");
        let lib = Library::scan(&LibraryKey::fixed(), &roots(dir.path()));
        assert_eq!(files(&lib), vec!["a.mkv", "deep/er/b.MP4"]);
    }

    #[test]
    fn file_id_stable_and_16_hex() {
        let key = LibraryKey::fixed();
        let id = file_id(&key, Path::new("/m"), Path::new("a/b.mkv"));
        assert_eq!(id, file_id(&key, Path::new("/m"), Path::new("a/b.mkv")));
        assert_eq!(id.0.len(), 16);
        assert!(id.0.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(id, file_id(&key, Path::new("/s"), Path::new("a/b.mkv")));
        assert_ne!(id, file_id(&LibraryKey([8; 32]), Path::new("/m"), Path::new("a/b.mkv")));
        // The same file in two folders, one inside the other, has an id in each.
        assert_ne!(id, file_id(&key, Path::new("/m/a"), Path::new("b.mkv")));
    }

    #[test]
    fn file_id_separator_independent() {
        let (key, root) = (LibraryKey::fixed(), Path::new("/m"));
        assert_eq!(
            file_id(&key, root, Path::new("a\\b.mkv")),
            file_id(&key, root, Path::new("a/b.mkv"))
        );
    }

    #[test]
    fn a_renamed_folder_keeps_its_files_and_one_no_longer_shared_does_not() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        touch(a.path(), "a.mkv");
        touch(b.path(), "b.mkv");
        let root = |name: &str, dir: &tempfile::TempDir| MediaRoot {
            name: name.into(),
            path: dir.path().to_path_buf(),
        };
        let mut lib = Library::scan(&LibraryKey::fixed(), &[root("A", &a), root("B", &b)]);
        let id = lib.files().find(|f| f.title == "a").unwrap().file_id.clone();
        assert!(lib.keep_roots(&[root("Renamed", &a)]));
        assert!(lib.get(&id).is_some());
        assert_eq!(files(&lib), vec!["a.mkv"]);
        let names: Vec<_> = lib
            .tree()
            .into_iter()
            .map(|n| match n {
                LibraryNode::Dir { name, .. } | LibraryNode::File { name, .. } => name,
            })
            .collect();
        assert_eq!(names, vec!["Renamed"]);
        assert!(!lib.keep_roots(&[root("Renamed", &a)]), "nothing changed");
    }

    #[test]
    fn subtitles_matched_with_labels() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["Movie.mkv", "Movie.srt", "Movie.en.ass", "Other.srt", "Movie2.srt"] {
            touch(dir.path(), f);
        }
        let lib = Library::scan(&LibraryKey::fixed(), &roots(dir.path()));
        let f = lib.files().next().unwrap();
        let subs: Vec<_> =
            f.subtitles.iter().map(|(s, _)| (s.label.clone(), s.ext.clone())).collect();
        assert_eq!(subs, vec![(Some("en".into()), "ass".into()), (None, "srt".into())]);
        assert_ne!(f.subtitles[0].0.index, f.subtitles[1].0.index);
        assert_eq!(f.title, "Movie");
    }

    #[test]
    fn scan_handles_unicode_and_spaces() {
        let dir = tempfile::tempdir().unwrap();
        touch(dir.path(), "Фильм (2019)/Серия 1.mkv");
        touch(dir.path(), "Фильм (2019)/Серия 1.ru.srt");
        let lib = Library::scan(&LibraryKey::fixed(), &roots(dir.path()));
        let f = lib.files().next().unwrap();
        assert_eq!(f.title, "Серия 1");
        assert_eq!(f.subtitles.len(), 1);
        assert_eq!(f.subtitles[0].0.label.as_deref(), Some("ru"));
        let rel = Path::new("Фильм (2019)/Серия 1.mkv");
        assert_eq!(f.file_id, file_id(&LibraryKey::fixed(), dir.path(), rel));
        assert!(lib.get(&f.file_id).is_some());
    }

    #[test]
    fn tree_lists_dirs_with_videos_only() {
        let dir = tempfile::tempdir().unwrap();
        touch(dir.path(), "b.mkv");
        touch(dir.path(), "Season 1/e1.mkv");
        touch(dir.path(), "empty/readme.txt");
        let lib = Library::scan(&LibraryKey::fixed(), &roots(dir.path()));
        let tree = lib.tree();
        assert_eq!(tree.len(), 1);
        let LibraryNode::Dir { name, children } = &tree[0] else { panic!() };
        assert_eq!(name, "Movies");
        let names: Vec<_> = children
            .iter()
            .map(|c| match c {
                LibraryNode::Dir { name, .. } | LibraryNode::File { name, .. } => name.clone(),
            })
            .collect();
        assert_eq!(names, vec!["Season 1", "b.mkv"]);
    }

    #[test]
    fn missing_root_is_skipped() {
        let lib = Library::scan(
            &LibraryKey::fixed(),
            &[MediaRoot { name: "X".into(), path: "/nonexistent/sppy".into() }],
        );
        assert_eq!(lib.files().count(), 0);
    }

    #[test]
    fn file_infos_for_room() {
        let dir = tempfile::tempdir().unwrap();
        touch(dir.path(), "Movie.mkv");
        touch(dir.path(), "Movie.srt");
        let lib = Library::scan(&LibraryKey::fixed(), &roots(dir.path()));
        let infos = lib.file_infos();
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].title, "Movie");
        assert_eq!(infos[0].subtitles.len(), 1);
    }
}

#[cfg(all(test, unix))]
mod pipe_tests {
    use super::*;

    /// Whoever asked for one, or read it for a fingerprint, would wait for ever.
    #[test]
    fn only_files_are_in_the_library() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("film.mkv"), b"x").unwrap();
        for name in ["pipe.mkv", "film.srt"] {
            let pipe = dir.path().join(name);
            assert!(std::process::Command::new("mkfifo").arg(pipe).status().unwrap().success());
        }
        let root = MediaRoot { name: "M".into(), path: dir.path().to_path_buf() };
        let lib = Library::scan(&LibraryKey::fixed(), &[root]);
        let found: Vec<_> = lib.files().map(|f| (f.title.as_str(), f.subtitles.len())).collect();
        assert_eq!(found, [("film", 0)]);
    }
}

#[cfg(all(test, unix))]
mod symlink_tests {
    use super::*;

    use std::os::unix::fs::symlink;

    fn root(name: &str, path: &Path) -> MediaRoot {
        MediaRoot { name: name.into(), path: path.to_path_buf() }
    }

    fn found(lib: &Library) -> Vec<(String, usize)> {
        lib.files()
            .map(|f| (f.rel_path.to_string_lossy().into_owned(), f.subtitles.len()))
            .collect()
    }

    /// A shared folder with links to a folder, a film and subtitles outside of it.
    fn links_out() -> (tempfile::TempDir, tempfile::TempDir) {
        let (shared, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (s, o) = (shared.path(), outside.path());
        std::fs::write(s.join("film.mkv"), b"x").unwrap();
        std::fs::create_dir(o.join("more")).unwrap();
        for f in ["private.mkv", "more/other.mkv", "film.srt", "more/film.en.srt"] {
            std::fs::write(o.join(f), b"x").unwrap();
        }
        symlink(o.join("private.mkv"), s.join("link.mkv")).unwrap();
        symlink(o.join("more"), s.join("dir")).unwrap();
        symlink(o.join("film.srt"), s.join("film.srt")).unwrap();
        symlink(o.join("more"), s.join("Subs")).unwrap();
        (shared, outside)
    }

    #[test]
    fn links_out_of_the_shared_folders_are_left_out() {
        let (shared, _outside) = links_out();
        let lib = Library::scan(&LibraryKey::fixed(), &[root("M", shared.path())]);
        assert_eq!(found(&lib), [("film.mkv".into(), 0)]);
    }

    #[test]
    fn links_out_are_followed_when_the_owner_allows_it() {
        let (shared, _outside) = links_out();
        let roots = [root("M", shared.path())];
        let lib = Library::scan_links(&LibraryKey::fixed(), &roots, OutsideLinks::Followed);
        let films: Vec<String> = found(&lib).into_iter().map(|(name, _)| name).collect();
        // `Subs` is the same folder as `dir`: looked through for films once.
        assert_eq!(films.len(), 3, "{films:?}");
        assert!(films.contains(&"link.mkv".into()), "{films:?}");
        assert!(found(&lib).contains(&("film.mkv".into(), 2)));
    }

    /// What is shared anyway may be linked to, and a shared folder may be a link itself.
    #[test]
    fn links_within_the_shared_folders_are_followed() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        for d in [&a, &b] {
            std::fs::create_dir(d).unwrap();
        }
        std::fs::write(b.join("film.mkv"), b"x").unwrap();
        symlink(b.join("film.mkv"), a.join("same.mkv")).unwrap();
        symlink(&b, dir.path().join("b-link")).unwrap();
        let roots = [root("A", &a), root("B", &dir.path().join("b-link"))];
        let lib = Library::scan(&LibraryKey::fixed(), &roots);
        assert_eq!(found(&lib), [("same.mkv".into(), 0), ("film.mkv".into(), 0)]);
    }

    /// A shared folder that is a link may be pointed elsewhere by its owner.
    #[test]
    fn a_shared_folder_pointed_elsewhere_is_still_served() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, current) =
            (dir.path().join("a"), dir.path().join("b"), dir.path().join("current"));
        for d in [&a, &b] {
            std::fs::create_dir(d).unwrap();
            std::fs::write(d.join("film.mkv"), b"x").unwrap();
        }
        symlink(&a, &current).unwrap();
        let lib = Library::scan(&LibraryKey::fixed(), &[root("M", &current)]);
        std::fs::remove_file(&current).unwrap();
        symlink(&b, &current).unwrap();
        assert!(lib.shared_places().may_open(&current.join("film.mkv")));
        assert!(!lib.shared_places().may_open(&a.join("film.mkv")));
    }

    /// Changed since the scan: a file that is now a link out, or a pipe.
    #[test]
    fn what_a_file_became_since_the_scan_is_looked_at_again() {
        let (dir, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let file = dir.path().join("film.mkv");
        std::fs::write(&file, b"x").unwrap();
        std::fs::write(outside.path().join("private"), b"x").unwrap();
        let roots = [root("M", dir.path())];
        let strict = Library::scan(&LibraryKey::fixed(), &roots);
        let lax = Library::scan_links(&LibraryKey::fixed(), &roots, OutsideLinks::Followed);
        assert!(strict.shared_places().may_open(&file));
        std::fs::remove_file(&file).unwrap();
        symlink(outside.path().join("private"), &file).unwrap();
        assert!(!strict.shared_places().may_open(&file));
        assert!(lax.shared_places().may_open(&file));
        std::fs::remove_file(&file).unwrap();
        assert!(!lax.shared_places().may_open(&file), "gone");
        assert!(std::process::Command::new("mkfifo").arg(&file).status().unwrap().success());
        assert!(!lax.shared_places().may_open(&file), "a pipe");
    }

    #[test]
    fn symlink_loop_is_scanned_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("a/movie.mkv"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.path(), dir.path().join("a/loop")).unwrap();
        let lib = Library::scan(
            &LibraryKey::fixed(),
            &[MediaRoot { name: "M".into(), path: dir.path().to_path_buf() }],
        );
        assert_eq!(lib.files().count(), 1);
    }
}

#[cfg(test)]
mod subtitle_match_tests {
    use super::*;

    fn subs_of(lib: &Library, title: &str) -> Vec<(Option<String>, String)> {
        let f = lib.files().find(|f| f.title == title).unwrap();
        f.subtitles
            .iter()
            .map(|(s, p)| (s.label.clone(), p.file_name().unwrap().to_string_lossy().into_owned()))
            .collect()
    }

    #[test]
    fn subtitles_match_case_insensitively() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Серия 1.mkv"), b"v").unwrap();
        std::fs::write(dir.path().join("серия 1.RU.SRT"), b"s").unwrap();
        let lib = Library::scan(
            &LibraryKey::fixed(),
            &[MediaRoot { name: "M".into(), path: dir.path().to_path_buf() }],
        );
        assert_eq!(subs_of(&lib, "Серия 1"), vec![(Some("ru".into()), "серия 1.RU.SRT".into())]);
    }

    #[test]
    fn subtitle_goes_to_the_longest_matching_video() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["Movie.mkv", "Movie.2019.mkv", "Movie.2019.srt", "Movie.en.srt"] {
            std::fs::write(dir.path().join(f), b"x").unwrap();
        }
        let lib = Library::scan(
            &LibraryKey::fixed(),
            &[MediaRoot { name: "M".into(), path: dir.path().to_path_buf() }],
        );
        assert_eq!(subs_of(&lib, "Movie.2019"), vec![(None, "Movie.2019.srt".into())]);
        assert_eq!(subs_of(&lib, "Movie"), vec![(Some("en".into()), "Movie.en.srt".into())]);
    }

    /// Two files of one film (another quality, another container): each has its subtitles,
    /// also those in a folder named after it.
    #[test]
    fn both_copies_of_a_film_get_its_subtitles() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("Subs/Film")).unwrap();
        for f in ["Film.mkv", "Film.mp4", "Film.srt", "Subs/Film/en.srt"] {
            std::fs::write(dir.path().join(f), b"x").unwrap();
        }
        let lib = Library::scan(
            &LibraryKey::fixed(),
            &[MediaRoot { name: "M".into(), path: dir.path().to_path_buf() }],
        );
        let found: Vec<_> = lib.files().map(|f| f.subtitles.len()).collect();
        assert_eq!(found, [2, 2]);
    }
}

#[cfg(test)]
mod subtitle_layout_tests {
    use super::*;

    fn put(root: &Path, rel: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }

    fn scan(root: &Path) -> Library {
        Library::scan(
            &LibraryKey::fixed(),
            &[MediaRoot { name: "M".into(), path: root.to_path_buf() }],
        )
    }

    fn subs_of(lib: &Library, title: &str) -> Vec<(Option<String>, String)> {
        let f = lib.files().find(|f| f.title == title).unwrap();
        f.subtitles
            .iter()
            .map(|(s, p)| (s.label.clone(), p.file_name().unwrap().to_string_lossy().into_owned()))
            .collect()
    }

    #[test]
    fn fuzzy_names_match() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "Movie.2019.1080p.mkv");
        put(dir.path(), "Movie (2019) 1080p.srt");
        put(dir.path(), "movie_2019_1080p [EN forced].ass");
        let lib = scan(dir.path());
        assert_eq!(
            subs_of(&lib, "Movie.2019.1080p"),
            vec![
                (None, "Movie (2019) 1080p.srt".into()),
                (Some("en.forced".into()), "movie_2019_1080p [EN forced].ass".into())
            ]
        );
    }

    #[test]
    fn subs_folder_next_to_the_video() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "Show/Episode 01.mkv");
        put(dir.path(), "Show/Episode 02.mkv");
        put(dir.path(), "Show/Subs/Episode 01.en.srt");
        put(dir.path(), "Show/SUBTITLES/Episode 02.srt");
        let lib = scan(dir.path());
        assert_eq!(
            subs_of(&lib, "Episode 01"),
            vec![(Some("en".into()), "Episode 01.en.srt".into())]
        );
        assert_eq!(subs_of(&lib, "Episode 02"), vec![(None, "Episode 02.srt".into())]);
    }

    #[test]
    fn per_video_folder_inside_subs_takes_any_name() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "Show/Episode 01.mkv");
        put(dir.path(), "Show/Subs/Episode 01/2_English.srt");
        put(dir.path(), "Show/Subs/Episode 01/3_Russian.srt");
        put(dir.path(), "Show/Subs/Episode 02/2_English.srt");
        let lib = scan(dir.path());
        assert_eq!(
            subs_of(&lib, "Episode 01"),
            vec![
                (Some("2.english".into()), "2_English.srt".into()),
                (Some("3.russian".into()), "3_Russian.srt".into())
            ]
        );
    }

    #[test]
    fn subtitle_index_is_stable_when_files_are_added() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "Movie.mkv");
        put(dir.path(), "Movie.ru.srt");
        let before = scan(dir.path()).files().next().unwrap().subtitles[0].0.index;
        put(dir.path(), "Movie.en.srt"); // sorts before "ru"
        let lib = scan(dir.path());
        let f = lib.files().next().unwrap();
        let ru = f.subtitles.iter().find(|(s, _)| s.label.as_deref() == Some("ru")).unwrap();
        assert_eq!(ru.0.index, before);
    }
}

#[cfg(test)]
mod vobsub_tests {
    use super::*;

    #[test]
    fn idx_and_sub_pair_is_one_subtitle() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["Movie.mkv", "Movie.idx", "Movie.sub", "Movie.en.srt", "Other.sub"] {
            std::fs::write(dir.path().join(f), b"x").unwrap();
        }
        let lib = Library::scan(
            &LibraryKey::fixed(),
            &[MediaRoot { name: "M".into(), path: dir.path().to_path_buf() }],
        );
        let f = lib.files().next().unwrap();
        let mut exts: Vec<_> = f.subtitles.iter().map(|(s, _)| s.ext.clone()).collect();
        exts.sort();
        assert_eq!(exts, vec!["idx".to_string(), "srt".to_string()]);
        let idx = f.subtitles.iter().find(|(s, _)| s.ext == "idx").unwrap().0.index;
        assert_eq!(f.subtitle_companions.get(&idx), Some(&dir.path().join("Movie.sub")));
    }

    #[test]
    fn lone_sub_file_is_still_a_subtitle() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["Movie.mkv", "Movie.sub"] {
            std::fs::write(dir.path().join(f), b"x").unwrap();
        }
        let lib = Library::scan(
            &LibraryKey::fixed(),
            &[MediaRoot { name: "M".into(), path: dir.path().to_path_buf() }],
        );
        let f = lib.files().next().unwrap();
        assert_eq!(f.subtitles.len(), 1);
        assert_eq!(f.subtitles[0].0.ext, "sub");
        assert!(f.subtitle_companions.is_empty());
    }
}

#[cfg(test)]
mod tree_order_tests {
    use super::*;

    #[test]
    fn tree_uses_natural_order() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["Season 10/e1.mkv", "Season 2/e1.mkv", "Season 1/e10.mkv", "Season 1/e2.mkv"] {
            let p = dir.path().join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        let lib = Library::scan(
            &LibraryKey::fixed(),
            &[MediaRoot { name: "Show".into(), path: dir.path().to_path_buf() }],
        );
        let LibraryNode::Dir { children, .. } = &lib.tree()[0] else { panic!() };
        let names = |nodes: &[LibraryNode]| -> Vec<String> {
            nodes
                .iter()
                .map(|n| match n {
                    LibraryNode::Dir { name, .. } | LibraryNode::File { name, .. } => name.clone(),
                })
                .collect()
        };
        assert_eq!(names(children), vec!["Season 1", "Season 2", "Season 10"]);
        let LibraryNode::Dir { children: s1, .. } = &children[0] else { panic!() };
        assert_eq!(names(s1), vec!["e2.mkv", "e10.mkv"]);
    }
}

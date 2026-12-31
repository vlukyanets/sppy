//! Shared media folders: checks for a new folder, and the `[[media]]` list in `server.toml`.

use std::path::{Path, PathBuf};

use sppy_proto::MediaFolderProblem;

use crate::config::MediaRoot;

/// A name for a new folder: its own name, made unique with " 2", " 3", ….
pub fn default_name(existing: &[MediaRoot], path: &Path) -> String {
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().trim().to_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Media".to_owned());
    let taken = |n: &str| existing.iter().any(|r| r.name == n);
    if !taken(&base) {
        return base;
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).expect("some number is free")
}

/// Check a folder before sharing it. `name` is trimmed; empty means [`default_name`].
pub fn new_folder(
    existing: &[MediaRoot],
    path: &Path,
    name: Option<&str>,
) -> Result<MediaRoot, MediaFolderProblem> {
    new_folder_beside(existing, path, name, real_path)
}

/// `path` with all links followed, as far as that can be told.
fn real_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// [`new_folder`], with `real` telling where the existing folders really are: they are not
/// looked at, as one of them may be on a drive that does not answer.
pub fn new_folder_beside(
    existing: &[MediaRoot],
    path: &Path,
    name: Option<&str>,
    real: impl Fn(&Path) -> PathBuf,
) -> Result<MediaRoot, MediaFolderProblem> {
    if !path.is_absolute() {
        return Err(MediaFolderProblem::NotAbsolute);
    }
    let meta = std::fs::metadata(path).map_err(|_| MediaFolderProblem::NotFound)?;
    if !meta.is_dir() {
        return Err(MediaFolderProblem::NotAFolder);
    }
    let wanted = real_path(path);
    if existing.iter().any(|r| r.path == path || real(&r.path) == wanted) {
        return Err(MediaFolderProblem::AlreadyShared);
    }
    let name = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) if existing.iter().any(|r| r.name == n) => {
            return Err(MediaFolderProblem::NameTaken);
        }
        Some(n) => n.to_owned(),
        None => default_name(existing, path),
    };
    Ok(MediaRoot { name, path: path.to_path_buf() })
}

/// A folder the host adds from the app must lie inside `root`, after resolving `..` and
/// symbolic links so that neither leads out of it.
pub fn check_within(path: &Path, root: &Path) -> Result<(), MediaFolderProblem> {
    if !path.is_absolute() {
        return Err(MediaFolderProblem::NotAbsolute);
    }
    let real_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    match std::fs::canonicalize(path) {
        Ok(real) if real.starts_with(&real_root) => Ok(()),
        Ok(_) => Err(MediaFolderProblem::OutsideMediaRoot),
        // Say "not found" only where the host may look: elsewhere that would tell them
        // which paths exist on the server.
        Err(_) => {
            let plain = !path.components().any(|c| c == std::path::Component::ParentDir);
            if plain && (path.starts_with(root) || path.starts_with(&real_root)) {
                Err(MediaFolderProblem::NotFound)
            } else {
                Err(MediaFolderProblem::OutsideMediaRoot)
            }
        }
    }
}

/// Make in the `[[media]]` tables of a `server.toml` text the change that leads from `before`
/// to `after`. Folders written there meanwhile, and everything else (other settings, comments,
/// order), stay as they are.
pub fn change_media_in_toml(
    text: &str,
    before: &[MediaRoot],
    after: &[MediaRoot],
) -> Result<String, ChangeError> {
    let mut doc: toml_edit::DocumentMut = text.parse()?;
    let mut tables = match doc.remove("media") {
        None => toml_edit::ArrayOfTables::new(),
        Some(item) if item.as_array().is_some_and(|a| a.is_empty()) => {
            toml_edit::ArrayOfTables::new()
        }
        // Also from `media = [{ … }]`.
        Some(item) => item.into_array_of_tables().map_err(|_| ChangeError::NotFolders)?,
    };
    let name = |t: &toml_edit::Table| t.get("name").and_then(|n| n.as_str()).map(str::to_owned);
    // The table of a folder: with its name, or with one written there meanwhile, but not
    // with that of another folder known at the same path.
    let find = |tables: &toml_edit::ArrayOfTables, r: &MediaRoot| {
        let at_path = |t: &toml_edit::Table| {
            t.get("path").and_then(|p| p.as_str()).is_some_and(|p| Path::new(p) == r.path)
        };
        let known = |n: &str| before.iter().chain(after).any(|k| k.path == r.path && k.name == n);
        tables.iter().position(|t| at_path(t) && name(t).as_ref() == Some(&r.name)).or_else(|| {
            tables.iter().position(|t| at_path(t) && !name(t).is_some_and(|n| known(&n)))
        })
    };
    let mut gone: Vec<&MediaRoot> = before.iter().filter(|r| !after.contains(r)).collect();
    // One that goes while another name comes for its path is renamed.
    let added: Vec<_> = after
        .iter()
        .filter(|r| !before.contains(r))
        .map(|r| (gone.iter().position(|g| g.path == r.path).map(|i| gone.remove(i)), r))
        .collect();
    for r in gone {
        if let Some(i) = find(&tables, r) {
            tables.remove(i);
        }
    }
    for (old, r) in added {
        let there = find(&tables, old.unwrap_or(r));
        let taken = |(i, t)| Some(i) != there && name(t).as_ref() == Some(&r.name);
        if tables.iter().enumerate().any(taken) {
            return Err(ChangeError::NameTaken);
        }
        match there.and_then(|i| tables.get_mut(i)) {
            Some(t) => t["name"] = toml_edit::value(r.name.as_str()),
            None => {
                let mut t = toml_edit::Table::new();
                t.insert("name", toml_edit::value(r.name.as_str()));
                t.insert("path", toml_edit::value(r.path.to_string_lossy().as_ref()));
                tables.push(t);
            }
        }
    }
    if !tables.is_empty() {
        doc.insert("media", toml_edit::Item::ArrayOfTables(tables));
    }
    Ok(doc.to_string())
}

/// Why the folders in a config file could not be changed.
#[derive(Debug, thiserror::Error)]
pub enum ChangeError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Toml(#[from] toml_edit::TomlError),
    #[error("`media` in it is not a list of folders")]
    NotFolders,
    #[error("another folder in it has this name")]
    NameTaken,
}

/// [`change_media_in_toml`] for the config file at `path` (created if missing).
pub fn change_media_in_file(
    path: &Path,
    before: &[MediaRoot],
    after: &[MediaRoot],
) -> Result<(), ChangeError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let new = change_media_in_toml(&text, before, after)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    Ok(crate::file::replace(path, new.as_bytes(), crate::file::Readers::AsBefore)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ServerConfig;

    fn root(name: &str, path: &Path) -> MediaRoot {
        MediaRoot { name: name.into(), path: path.to_path_buf() }
    }

    #[test]
    fn default_name_is_the_folder_name_made_unique() {
        let existing =
            vec![root("Movies", Path::new("/a/Movies")), root("Movies 2", Path::new("/b"))];
        assert_eq!(default_name(&existing, Path::new("/c/Series")), "Series");
        assert_eq!(default_name(&existing, Path::new("/c/Movies")), "Movies 3");
        assert_eq!(default_name(&[], Path::new("/")), "Media");
    }

    #[test]
    fn new_folder_checks_the_path_and_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let movies = dir.path().join("Movies");
        std::fs::create_dir(&movies).unwrap();
        let file = dir.path().join("a.mkv");
        std::fs::write(&file, b"x").unwrap();

        let ok = new_folder(&[], &movies, None).unwrap();
        assert_eq!(ok, root("Movies", &movies));
        assert_eq!(new_folder(&[], &movies, Some("  Films ")).unwrap().name, "Films");

        assert_eq!(
            new_folder(&[], Path::new("rel/dir"), None),
            Err(MediaFolderProblem::NotAbsolute)
        );
        let missing = dir.path().join("nope");
        assert_eq!(new_folder(&[], &missing, None), Err(MediaFolderProblem::NotFound));
        assert_eq!(new_folder(&[], &file, None), Err(MediaFolderProblem::NotAFolder));
        let existing = vec![ok];
        assert_eq!(new_folder(&existing, &movies, None), Err(MediaFolderProblem::AlreadyShared));
        let same_via_dots = dir.path().join("Movies/../Movies");
        assert_eq!(
            new_folder(&existing, &same_via_dots, None),
            Err(MediaFolderProblem::AlreadyShared)
        );
        let other = dir.path().join("Other");
        std::fs::create_dir(&other).unwrap();
        assert_eq!(
            new_folder(&existing, &other, Some("Movies")),
            Err(MediaFolderProblem::NameTaken)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_new_folder_is_checked_without_a_look_at_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let (films, link) = (dir.path().join("Films"), dir.path().join("link"));
        std::fs::create_dir(&films).unwrap();
        std::os::unix::fs::symlink(&films, &link).unwrap();
        let existing = [root("Link", &link)];
        let add = |real: &Path| new_folder_beside(&existing, &films, None, |_| real.to_path_buf());
        assert_eq!(add(&link), Ok(root("Films", &films)), "the link was followed");
        assert_eq!(add(&real_path(&films)), Err(MediaFolderProblem::AlreadyShared));
    }

    #[test]
    fn only_folders_inside_the_media_root_may_be_added() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("media");
        let movies = root.join("Movies");
        let outside = dir.path().join("private");
        std::fs::create_dir_all(&movies).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        assert_eq!(check_within(&movies, &root), Ok(()));
        assert_eq!(check_within(&root, &root), Ok(()));
        assert_eq!(check_within(&outside, &root), Err(MediaFolderProblem::OutsideMediaRoot));
        // The root of the file system (`/`, or `C:\` on Windows, where `/` is not absolute).
        let fs_root = dir.path().ancestors().last().expect("a path has a root");
        assert_eq!(check_within(fs_root, &root), Err(MediaFolderProblem::OutsideMediaRoot));
        let dots = root.join("../private");
        assert_eq!(check_within(&dots, &root), Err(MediaFolderProblem::OutsideMediaRoot));
        assert_eq!(check_within(Path::new("media"), &root), Err(MediaFolderProblem::NotAbsolute));
        // A missing folder is reported as missing only inside the root: outside it the
        // answer must not tell whether a path exists.
        assert_eq!(check_within(&root.join("nope"), &root), Err(MediaFolderProblem::NotFound));
        assert_eq!(
            check_within(&dir.path().join("nope"), &root),
            Err(MediaFolderProblem::OutsideMediaRoot)
        );
        assert_eq!(
            check_within(&root.join("../nope"), &root),
            Err(MediaFolderProblem::OutsideMediaRoot)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_inside_the_media_root_cannot_lead_out_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("media");
        let outside = dir.path().join("private");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        assert_eq!(
            check_within(&root.join("link"), &root),
            Err(MediaFolderProblem::OutsideMediaRoot)
        );
        // The root itself may be a link.
        let root_link = dir.path().join("media-link");
        std::os::unix::fs::symlink(&root, &root_link).unwrap();
        std::fs::create_dir(root.join("Movies")).unwrap();
        assert_eq!(check_within(&root.join("Movies"), &root_link), Ok(()));
    }

    #[test]
    fn media_list_is_changed_and_the_rest_kept() {
        let text = "# my server\nlisten = \"0.0.0.0:9000\" # port for friends\n\n\
                    [[media]]\nname = \"Old\"\npath = \"/old\"\n";
        let old = [root("Old", Path::new("/old"))];
        let roots =
            [root("Movies", Path::new("/srv/movies")), root("Series", Path::new("/srv/tv"))];
        let new = change_media_in_toml(text, &old, &roots).unwrap();
        assert!(new.starts_with("# my server\nlisten = \"0.0.0.0:9000\" # port for friends\n"));
        assert!(!new.contains("Old"));
        let parsed = ServerConfig::from_toml(&new).unwrap();
        assert_eq!(parsed.listen.port(), 9000);
        assert_eq!(parsed.media, roots);

        let emptied = change_media_in_toml(&new, &roots, &[]).unwrap();
        assert!(!emptied.contains("media"));
        assert_eq!(ServerConfig::from_toml(&emptied).unwrap().listen.port(), 9000);

        let renamed = [root("Films", Path::new("/srv/movies")), roots[1].clone()];
        let new = change_media_in_toml(&new, &roots, &renamed).unwrap();
        assert_eq!(ServerConfig::from_toml(&new).unwrap().media, renamed);

        let inline = "media = [{ name = \"Old\", path = \"/old\" }]\n";
        let new = change_media_in_toml(inline, &old, &[&old[..], &roots[..1]].concat()).unwrap();
        assert_eq!(ServerConfig::from_toml(&new).unwrap().media, [&old[..], &roots[..1]].concat());
    }

    #[test]
    fn a_folder_is_added_to_an_empty_list() {
        let m = [root("M", Path::new("/m"))];
        let new = change_media_in_toml("media = []\n", &[], &m).unwrap();
        assert_eq!(ServerConfig::from_toml(&new).unwrap().media, m);
    }

    /// Of a folder shared under two names, the one that was removed goes.
    #[test]
    fn two_names_of_one_folder_are_told_apart() {
        let (a, b) = (root("A", Path::new("/x")), root("B", Path::new("/x")));
        let change = |text: &str, before: &[MediaRoot], after: &[MediaRoot]| {
            let new = change_media_in_toml(text, before, after).unwrap();
            assert_eq!(ServerConfig::from_toml(&new).unwrap().media, after, "{new}");
            new
        };
        let both = [a.clone(), b.clone()];
        let text = change("", &[], &both);
        change(&text, &both, &both[1..]);
        let text = change(&text, &both, &both[..1]);
        change(&text, &both[..1], &both);
    }

    #[test]
    fn saving_creates_or_updates_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/server.toml");
        change_media_in_file(&path, &[], &[root("M", Path::new("/m"))]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(ServerConfig::from_toml(&text).unwrap().media, [root("M", Path::new("/m"))]);
        assert!(!dir.path().join("sub/server.toml.tmp").exists());
    }

    /// The owner may have closed it to others.
    #[cfg(unix)]
    #[test]
    fn a_config_file_keeps_who_may_read_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.toml");
        for mode in [0o600, 0o640, 0o644] {
            std::fs::write(&file, "").unwrap();
            std::fs::set_permissions(&file, PermissionsExt::from_mode(mode)).unwrap();
            let films = [root("Films", Path::new("/films"))];
            change_media_in_file(&file, &[], &films).unwrap();
            let now = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(now, mode, "{now:o}");
        }
    }
}

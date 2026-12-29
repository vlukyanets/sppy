//! Where the shared folders really are, and what may be opened there.

use std::fs;
use std::path::{Path, PathBuf};

use sppy_common::config::MediaRoot;

/// What becomes of symbolic links that lead out of the shared folders.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OutsideLinks {
    #[default]
    LeftOut,
    Followed,
}

/// The shared folders, and whether links may lead out of them.
#[derive(Debug, Clone, Default)]
pub struct SharedPlaces {
    /// Their paths as configured: one that is a link may be pointed elsewhere at any time.
    roots: Vec<PathBuf>,
    links: OutsideLinks,
}

/// Whether no part of `path` below `root` is a link.
fn without_links(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
        && path
            .ancestors()
            .take_while(|p| *p != root)
            .all(|p| fs::symlink_metadata(p).is_ok_and(|m| !m.file_type().is_symlink()))
}

impl SharedPlaces {
    pub(crate) fn new(roots: &[MediaRoot], links: OutsideLinks) -> SharedPlaces {
        SharedPlaces { roots: roots.iter().map(|r| r.path.clone()).collect(), links }
    }

    /// Only the folders among `roots` are shared from now on.
    pub(super) fn keep(&mut self, roots: &[MediaRoot]) {
        self.roots.retain(|path| roots.iter().any(|r| r.path == *path));
    }

    /// The folder `path` is in before the others: those are asked only about a link into
    /// them, so that one that does not answer holds up nothing else.
    fn own_first(&self, path: &Path) -> impl Iterator<Item = &PathBuf> {
        let own = |root: &&PathBuf| path.starts_with(root);
        self.roots.iter().filter(own).chain(self.roots.iter().filter(move |r| !own(r)))
    }

    /// The shared folder `path` is in, as configured; the innermost, which may be a drive of
    /// its own.
    pub fn root_of(&self, path: &Path) -> Option<&Path> {
        let around = self.roots.iter().filter(|root| path.starts_with(root));
        around.max_by_key(|root| root.components().count()).map(PathBuf::as_path)
    }

    /// Whether `path`, all links followed, lies in a shared folder, or need not.
    pub(super) fn holds(&self, path: &Path) -> bool {
        if self.links == OutsideLinks::Followed {
            return true;
        }
        match fs::canonicalize(path) {
            Ok(real) => self
                .own_first(path)
                .any(|root| fs::canonicalize(root).is_ok_and(|root| real.starts_with(root))),
            // Some Windows drives (RAM disks, for one) cannot tell real paths.
            Err(_) => self.roots.iter().any(|root| without_links(path, root)),
        }
    }

    /// Whether `path` may be opened for someone: it is a file (whoever opened a named pipe
    /// could wait for ever), and one that is shared. It may have changed since the scan.
    pub fn may_open(&self, path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|m| m.is_file()) && self.holds(path)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_folder_of_a_file_is_asked_first() {
        let roots = ["/gone", "/films", "/other"].map(PathBuf::from);
        let places = SharedPlaces { roots: roots.to_vec(), links: OutsideLinks::LeftOut };
        let first: Vec<_> = places.own_first(Path::new("/films/a.mkv")).collect();
        assert_eq!(first, ["/films", "/gone", "/other"].map(Path::new));
    }

    /// A network drive mounted inside a shared folder, and shared itself.
    #[test]
    fn a_folder_shared_inside_another_has_its_own_files() {
        let roots = ["/media", "/media/nas", "/media/nas/films"].map(PathBuf::from);
        let places = SharedPlaces { roots: roots.to_vec(), links: OutsideLinks::LeftOut };
        assert_eq!(places.root_of(Path::new("/media/nas/a.mkv")), Some(Path::new("/media/nas")));
        assert_eq!(places.root_of(Path::new("/media/a.mkv")), Some(Path::new("/media")));
        assert_eq!(places.root_of(Path::new("/other/a.mkv")), None);
    }

    #[test]
    fn a_link_anywhere_below_the_folder_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/film.mkv"), b"x").unwrap();
        std::os::unix::fs::symlink(root.join("sub"), root.join("link")).unwrap();
        assert!(without_links(&root.join("sub/film.mkv"), &root));
        assert!(!without_links(&root.join("link/film.mkv"), &root));
        assert!(!without_links(&dir.path().join("film.mkv"), &root));
        assert!(!without_links(&root.join("gone.mkv"), &root));
    }
}

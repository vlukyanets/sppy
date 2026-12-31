//! Files replaced as a whole: whoever reads one, also after a crash, finds the old content or
//! the new, never half of it.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

/// Who may read the new file (Unix; on Windows its folder decides).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readers {
    /// Its owner only: it holds a secret.
    Owner,
    /// The rights stay as they are on the file it takes the place of. Its owner and group do
    /// not: they are those of this program.
    AsBefore,
}

/// Write `bytes` to `path`. The callers cannot wait for the disk: what was written just before
/// a power cut may be lost.
pub fn replace(path: &Path, bytes: &[u8], readers: Readers) -> io::Result<()> {
    write(path, bytes, readers, false)
}

/// Write `bytes`, for its owner only, to `path`, and wait until the disk has them.
pub fn replace_private_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write(path, bytes, Readers::Owner, true)
}

fn write(path: &Path, bytes: &[u8], readers: Readers, sync: bool) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    // One left from a write that was cut short may refuse to be written, be open elsewhere or
    // lead to another file: never that one. If it cannot be removed, creating it says so.
    let _ = std::fs::remove_file(&tmp);
    let mut file = create(tmp.as_ref(), path, readers)?;
    file.write_all(bytes)?;
    if sync {
        file.sync_all()?;
    }
    // Windows does not rename a file that is open.
    drop(file);
    std::fs::rename(&tmp, path)
}

#[cfg(unix)]
fn create(tmp: &Path, path: &Path, readers: Readers) -> io::Result<File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mode = match readers {
        Readers::Owner => Some(0o600),
        Readers::AsBefore => std::fs::metadata(path).ok().map(|m| m.permissions().mode() & 0o777),
    };
    let mut options = File::options();
    options.write(true).create_new(true);
    if mode.is_some() {
        options.mode(0o600);
    }
    let file = options.open(tmp)?;
    if let Some(mode) = mode {
        // A new file gets no more than the umask allows. Some file systems (FAT, network
        // shares) know no modes and refuse: that must not keep the file from being written.
        let _ = file.set_permissions(PermissionsExt::from_mode(mode));
    }
    Ok(file)
}

#[cfg(not(unix))]
fn create(tmp: &Path, _: &Path, _: Readers) -> io::Result<File> {
    File::create_new(tmp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_replaced_and_nothing_else_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.toml");
        for text in ["a longer text", "short"] {
            replace(&file, text.as_bytes(), Readers::AsBefore).unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        }
        replace_private_synced(&file, b"new").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// What a write that was cut short has left is not written into: it may refuse that, be
    /// open elsewhere, or lead to another file.
    #[cfg(unix)]
    #[test]
    fn a_rest_of_an_earlier_write_is_out_of_the_way() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let [file, rest, other] = ["a.toml", "a.toml.tmp", "other"].map(|n| dir.path().join(n));
        std::fs::write(&rest, "half").unwrap();
        std::fs::set_permissions(&rest, PermissionsExt::from_mode(0o444)).unwrap();
        replace(&file, b"new", Readers::AsBefore).expect("the rest is in the way");
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        std::fs::write(&other, "other").unwrap();
        std::os::unix::fs::symlink(&other, &rest).unwrap();
        replace(&file, b"newer", Readers::Owner).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"newer");
        assert_eq!(std::fs::read(&other).unwrap(), b"other");
    }

    /// Neither the file before nor a rest of an earlier write opens a secret to others.
    #[cfg(unix)]
    #[test]
    fn a_secret_is_for_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("key");
        let write: [fn(&Path) -> io::Result<()>; 2] = [
            |file| replace(file, b"secret", Readers::Owner),
            |file| replace_private_synced(file, b"secret"),
        ];
        for write in write {
            for open in ["key", "key.tmp"].map(|name| dir.path().join(name)) {
                std::fs::write(&open, "").unwrap();
                std::fs::set_permissions(&open, PermissionsExt::from_mode(0o644)).unwrap();
            }
            write(&file).unwrap();
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}

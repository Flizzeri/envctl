//! The host filesystem, as validation sees it.
//!
//! Validation reads the host only through [`HostFs`], so its logic runs
//! against a fake in tests (`testing::FakeFs`, behind the `testing`
//! feature) and against [`StdFs`] for real.

use std::fmt;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

/// What a path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Directory,
    File,
    Symlink,
    Socket,
    /// A device, a pipe, or anything else.
    Other,
}

impl fmt::Display for FileKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Directory => "a directory",
            Self::File => "a regular file",
            Self::Symlink => "a symbolic link",
            Self::Socket => "a socket",
            Self::Other => "a device, pipe or other special file",
        })
    }
}

/// Device and inode: what a file or folder is, whatever it is called.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Identity {
    pub dev: u64,
    pub ino: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub kind: FileKind,
    pub identity: Identity,
    /// The permission bits, with setuid, setgid and sticky (`0o7777`).
    pub mode: u32,
}

/// Read-only access to the host filesystem. Implementations never change it.
pub trait HostFs {
    /// Follow every symbolic link and remove `.` and `..`. Fails, with
    /// [`io::ErrorKind::NotFound`], if the path does not exist.
    fn resolve(&self, path: &Path) -> io::Result<PathBuf>;
    /// Metadata of what the path points at (symbolic links followed).
    fn metadata(&self, path: &Path) -> io::Result<Meta>;
    /// Metadata of the path itself (a final symbolic link is not followed).
    fn symlink_metadata(&self, path: &Path) -> io::Result<Meta>;
}

/// The real filesystem, on `std::fs`.
#[derive(Debug, Clone, Copy, Default)]
pub struct StdFs;

fn meta_of(m: &std::fs::Metadata) -> Meta {
    let t = m.file_type();
    let kind = if t.is_dir() {
        FileKind::Directory
    } else if t.is_file() {
        FileKind::File
    } else if t.is_symlink() {
        FileKind::Symlink
    } else if t.is_socket() {
        FileKind::Socket
    } else {
        FileKind::Other
    };
    Meta {
        kind,
        identity: Identity {
            dev: m.dev(),
            ino: m.ino(),
        },
        mode: m.mode() & 0o7777,
    }
}

impl HostFs for StdFs {
    fn resolve(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }

    fn metadata(&self, path: &Path) -> io::Result<Meta> {
        std::fs::metadata(path).map(|m| meta_of(&m))
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<Meta> {
        std::fs::symlink_metadata(path).map(|m| meta_of(&m))
    }
}

/// A filesystem read that failed, and on which path.
#[derive(Debug)]
pub struct FsError {
    pub path: PathBuf,
    pub source: io::Error,
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cannot read `{}`: {}", self.path.display(), self.source)
    }
}

impl std::error::Error for FsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

fn read_err(path: &Path) -> impl FnOnce(io::Error) -> FsError + '_ {
    move |source| FsError {
        path: path.to_path_buf(),
        source,
    }
}

/// Whether `a` is inside `b`, compared by identity (device and inode), not
/// by text.
///
/// **Inside includes equality**: `a` is inside `b` when `b`'s identity is
/// that of `a` itself or of any of `a`'s parent folders. So a path is inside
/// itself and inside any other spelling of itself (a symbolic link, a case
/// alias). [`contains`] is the exact reverse and includes equality too, so
/// `is_inside(fs, a, b)` equals `contains(fs, b, a)` always.
///
/// Both paths must exist and be absolute. `a` is resolved first (symbolic
/// links followed), then each of its ancestors is read. Fails closed: any
/// path that cannot be read is an error, never "not inside".
pub fn is_inside(fs: &dyn HostFs, a: &Path, b: &Path) -> Result<bool, FsError> {
    let b_id = fs.metadata(b).map_err(read_err(b))?.identity;
    let resolved = fs.resolve(a).map_err(read_err(a))?;
    for ancestor in resolved.ancestors() {
        let id = fs.metadata(ancestor).map_err(read_err(ancestor))?.identity;
        if id == b_id {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `a` contains `b`: the reverse of [`is_inside`], and equality
/// counts. See [`is_inside`] for how paths are compared.
pub fn contains(fs: &dyn HostFs, a: &Path, b: &Path) -> Result<bool, FsError> {
    is_inside(fs, b, a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::path::Path;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn resolves_a_symlink_chain() {
        let t = tmp();
        let real = t.path().canonicalize().unwrap().join("real");
        std::fs::create_dir(&real).unwrap();
        let a = t.path().join("a");
        let b = t.path().join("b");
        std::os::unix::fs::symlink(&real, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        let dotted = b.join(".").join("..").join("b");
        assert_eq!(StdFs.resolve(&dotted).unwrap(), real);
    }

    #[test]
    fn a_missing_path_is_reported_as_not_found() {
        let t = tmp();
        let e = StdFs.resolve(&t.path().join("nope")).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        let e = StdFs.metadata(&t.path().join("nope")).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn kinds_are_detected() {
        let t = tmp();
        let dir = t.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        let file = t.path().join("f");
        std::fs::write(&file, b"x").unwrap();
        let link = t.path().join("l");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        let sock = t.path().join("s");
        let _listener = UnixListener::bind(&sock).unwrap();

        assert_eq!(StdFs.metadata(&dir).unwrap().kind, FileKind::Directory);
        assert_eq!(StdFs.metadata(&file).unwrap().kind, FileKind::File);
        assert_eq!(StdFs.metadata(&sock).unwrap().kind, FileKind::Socket);
        // Following the link gives the target; lstat gives the link.
        assert_eq!(StdFs.metadata(&link).unwrap().kind, FileKind::Directory);
        assert_eq!(
            StdFs.symlink_metadata(&link).unwrap().kind,
            FileKind::Symlink
        );
    }

    #[test]
    fn the_mode_is_the_permission_bits_of_the_path_itself() {
        use std::os::unix::fs::PermissionsExt;
        let t = tmp();
        let dir = t.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o1755)).unwrap();
        assert_eq!(StdFs.symlink_metadata(&dir).unwrap().mode, 0o1755);
        assert_eq!(StdFs.metadata(&dir).unwrap().mode, 0o1755);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(StdFs.metadata(&dir).unwrap().mode, 0o775);
        // lstat of a link gives the link's mode, not the folder's.
        let link = t.path().join("l");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert_ne!(StdFs.symlink_metadata(&link).unwrap().mode, 0o775);
        assert_eq!(StdFs.metadata(&link).unwrap().mode, 0o775);
    }

    #[test]
    fn two_spellings_of_one_directory_share_an_identity() {
        let t = tmp();
        let dir = t.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        let link = t.path().join("l");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        let other = t.path().join("e");
        std::fs::create_dir(&other).unwrap();

        let a = StdFs.metadata(&dir).unwrap().identity;
        let b = StdFs.metadata(&link).unwrap().identity;
        let c = StdFs.metadata(&other).unwrap().identity;
        assert_eq!(a, b);
        assert_ne!(a, c);
        // lstat of the link is the link itself, not the directory.
        assert_ne!(StdFs.symlink_metadata(&link).unwrap().identity, a);
        let _: &Path = t.path();
    }
}

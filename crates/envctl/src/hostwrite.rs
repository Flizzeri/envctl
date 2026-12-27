//! Writing to the host: envctl's own files, atomically with exact modes, and
//! the mount points `apply` creates in the user's folders. Nothing else is
//! ever created outside the state folder.

use crate::desired::KindName;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("cannot {action} `{}`: {source}", path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("`{}` {why}; refused", path.display())]
    Refused { path: PathBuf, why: String },
}

fn io<'a>(action: &'static str, path: &'a Path) -> impl FnOnce(std::io::Error) -> HostError + 'a {
    move |source| HostError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}

fn refused(path: &Path, why: impl Into<String>) -> HostError {
    HostError::Refused {
        path: path.to_path_buf(),
        why: why.into(),
    }
}

/// Set exactly `mode`: the mode asked of the system at creation is cut by
/// the umask.
fn chmod(path: &Path, mode: u32) -> Result<(), HostError> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(io("set the mode of", path))
}

/// Write `bytes` to `path`: a new file next to it, then a rename. The file
/// has exactly `mode`, whatever the umask. A symbolic link at `path` is
/// replaced, not written through.
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<(), HostError> {
    let name = path
        .file_name()
        .ok_or_else(|| refused(path, "has no file name"))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    // A leftover can only be from a crash: envctl's folders are private and
    // an environment's lock is held.
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(io("remove", &tmp)(e));
        }
        _ => {}
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)
        .map_err(io("create", &tmp))?;
    file.set_permissions(std::fs::Permissions::from_mode(mode))
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all())
        .map_err(io("write", &tmp))?;
    std::fs::rename(&tmp, path).map_err(io("rename into place", path))?;
    if let Some(parent) = path.parent() {
        File::open(parent)
            .and_then(|d| d.sync_all())
            .map_err(io("sync", parent))?;
    }
    Ok(())
}

/// Make the folder `path` with exactly `mode`, or set that mode on a folder
/// that is there. Its parent must exist, and `path` must not be a symbolic
/// link or a file.
pub fn ensure_dir(path: &Path, mode: u32) -> Result<(), HostError> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(refused(path, "is a symbolic link, not a folder"));
        }
        Ok(m) if !m.is_dir() => return Err(refused(path, "is not a folder")),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            DirBuilder::new()
                .mode(mode)
                .create(path)
                .map_err(io("create", path))?;
        }
        Err(e) => return Err(io("inspect", path)(e)),
    }
    chmod(path, mode)
}

/// Create the mount point `path` as an empty folder (mode 0755) or file
/// (mode 0644). Its parent must exist: nothing above it is made. A mount
/// point that is already there, of the right kind, is left alone. Returns
/// whether it was created.
pub fn create_mount_point(path: &Path, kind: KindName) -> Result<bool, HostError> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(refused(
                path,
                "is a symbolic link, not the mount point `plan` listed",
            ));
        }
        Ok(m) => {
            let there = if m.is_dir() {
                "a folder"
            } else {
                "not a folder"
            };
            return match (kind, m.is_dir(), m.is_file()) {
                (KindName::Directory, true, _) | (KindName::File, _, true) => Ok(false),
                _ => Err(refused(
                    path,
                    format!(
                        "is {there}, but the mount point has to be a {}",
                        kind.word()
                    ),
                )),
            };
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io("inspect", path)(e)),
    }
    let (made, mode) = match kind {
        KindName::Directory => (DirBuilder::new().mode(0o755).create(path), 0o755),
        KindName::File => (
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .open(path)
                .map(drop),
            0o644,
        ),
    };
    match made {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(refused(
                path,
                "cannot be created, because its parent folder does not exist (envctl creates the mount point only, never the folders above it)",
            ));
        }
        Err(e) => return Err(io("create", path)(e)),
    }
    chmod(path, mode)?;
    Ok(true)
}

/// Open `path` as a folder, not through a symbolic link, and check that
/// `uid` owns it. The descriptor is what is checked and what is changed, so
/// the path cannot be swapped in between.
fn open_own_folder(path: &Path, uid: u32) -> Result<rustix::fd::OwnedFd, HostError> {
    use rustix::fs::{Mode, OFlags};
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|errno| match errno {
        // A link where a folder belongs ends here with `NOFOLLOW`: `ELOOP`,
        // or `ENOTDIR` as `DIRECTORY` sees it.
        rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR => refused(
            path,
            "is not a folder, or is a symbolic link; changing its mode would change another path",
        ),
        other => io("open", path)(other.into()),
    })?;
    let stat = rustix::fs::fstat(&fd).map_err(|e| io("inspect", path)(e.into()))?;
    if stat.st_uid != uid {
        return Err(refused(
            path,
            format!(
                "is owned by user {}, not by you (user {uid}); envctl changes only folders you own",
                stat.st_uid
            ),
        ));
    }
    Ok(fd)
}

/// Check that `path` is a folder owned by `uid`, reached without following a
/// symbolic link. Changes nothing.
pub fn check_own_folder(path: &Path, uid: u32) -> Result<(), HostError> {
    open_own_folder(path, uid).map(drop)
}

/// Add group write (`0o020`) to the folder `path`, and change no other bit.
/// It must be a folder owned by `uid`, reached without following a symbolic
/// link. Returns whether the mode changed.
pub fn add_group_write(path: &Path, uid: u32) -> Result<bool, HostError> {
    const GROUP_WRITE: u32 = 0o020;
    // The same descriptor opened with `O_DIRECTORY|O_NOFOLLOW`, as a `File`:
    // its metadata is `fstat`, and `mode()` is a `u32` on every system.
    let fd = File::from(open_own_folder(path, uid)?);
    let have = fd.metadata().map_err(io("inspect", path))?.mode() & 0o7777;
    if have & GROUP_WRITE != 0 {
        return Ok(false);
    }
    let raw = rustix::fs::RawMode::try_from(have | GROUP_WRITE)
        .map_err(|_| refused(path, "has a mode envctl cannot represent"))?;
    rustix::fs::fchmod(&fd, rustix::fs::Mode::from_raw_mode(raw))
        .map_err(|e| io("set the mode of", path)(e.into()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().mode() & 0o7777
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn an_atomic_write_has_exactly_the_mode_whatever_the_umask() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a");
        write_atomic(&f, b"one", 0o664).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"one");
        // 0664 is more than the usual umask 022 leaves.
        assert_eq!(mode(&f), 0o664);
        let g = t.path().join("b");
        write_atomic(&g, b"x", 0o600).unwrap();
        assert_eq!(mode(&g), 0o600);
    }

    #[test]
    fn an_atomic_write_replaces_the_file_with_a_new_one_and_leaves_nothing_behind() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a");
        write_atomic(&f, b"one", 0o644).unwrap();
        let first = std::fs::metadata(&f).unwrap().ino();
        write_atomic(&f, b"two", 0o644).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"two");
        assert_ne!(std::fs::metadata(&f).unwrap().ino(), first, "renamed in");
        assert_eq!(names(t.path()), ["a"]);
    }

    #[test]
    fn a_leftover_temporary_file_does_not_stop_the_write() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a");
        std::fs::write(t.path().join(".a.tmp"), b"junk").unwrap();
        write_atomic(&f, b"ok", 0o644).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"ok");
        assert_eq!(names(t.path()), ["a"]);
    }

    #[test]
    fn an_atomic_write_does_not_write_through_a_symbolic_link() {
        let t = tempfile::tempdir().unwrap();
        let target = t.path().join("target");
        std::fs::write(&target, b"keep").unwrap();
        let f = t.path().join("a");
        symlink(&target, &f).unwrap();
        write_atomic(&f, b"new", 0o644).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        assert_eq!(std::fs::read(&f).unwrap(), b"new");
        assert!(!std::fs::symlink_metadata(&f).unwrap().is_symlink());
    }

    #[test]
    fn a_missing_parent_is_an_error() {
        let t = tempfile::tempdir().unwrap();
        let e = write_atomic(&t.path().join("no/a"), b"x", 0o644).unwrap_err();
        assert!(
            e.to_string().contains("no/a") || e.to_string().contains("no/"),
            "{e}"
        );
    }

    #[test]
    fn a_folder_gets_exactly_its_mode_and_is_not_made_recursively() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        ensure_dir(&d, 0o775).unwrap();
        assert!(d.is_dir());
        assert_eq!(mode(&d), 0o775);
        // An existing folder is brought to the mode.
        ensure_dir(&d, 0o755).unwrap();
        assert_eq!(mode(&d), 0o755);
        let e = ensure_dir(&t.path().join("no/d"), 0o755).unwrap_err();
        assert!(matches!(e, HostError::Io { .. }), "{e}");
        assert!(!t.path().join("no").exists());
    }

    #[test]
    fn a_link_or_a_file_where_a_folder_belongs_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = t.path().join("link");
        symlink(&real, &link).unwrap();
        let e = ensure_dir(&link, 0o755).unwrap_err();
        assert!(matches!(e, HostError::Refused { .. }), "{e}");
        assert_eq!(mode(&real), 0o700, "the link's target is left alone");
        let file = t.path().join("file");
        std::fs::write(&file, b"").unwrap();
        let e = ensure_dir(&file, 0o755).unwrap_err();
        assert!(matches!(e, HostError::Refused { .. }), "{e}");
    }

    fn set_mode(p: &Path, m: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    }

    fn me() -> u32 {
        rustix::process::getuid().as_raw()
    }

    #[test]
    fn group_write_is_added_and_no_other_bit_changes() {
        let t = tempfile::tempdir().unwrap();
        for (before, after) in [
            (0o755, 0o775),
            (0o700, 0o720),
            (0o1755, 0o1775),
            (0o2755, 0o2775),
            (0o3750, 0o3770),
            (0o555, 0o575),
        ] {
            let d = t.path().join(format!("d{before:o}"));
            std::fs::create_dir(&d).unwrap();
            set_mode(&d, before);
            if mode(&d) != before {
                // The system drops setgid from a folder of a group the user
                // is not in: nothing to test with that bit here.
                assert!(before & 0o2000 != 0, "{before:o} was not set");
                continue;
            }
            assert!(add_group_write(&d, me()).unwrap(), "{before:o}");
            assert_eq!(mode(&d), after, "{before:o}");
        }
    }

    #[test]
    fn a_folder_that_has_group_write_is_left_as_it_is() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        std::fs::create_dir(&d).unwrap();
        set_mode(&d, 0o1775);
        assert!(!add_group_write(&d, me()).unwrap());
        assert_eq!(mode(&d), 0o1775);
    }

    #[test]
    fn a_link_or_a_file_or_a_missing_path_is_refused_and_nothing_changes() {
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        set_mode(&real, 0o755);
        let link = t.path().join("link");
        symlink(&real, &link).unwrap();
        let e = add_group_write(&link, me()).unwrap_err();
        assert!(e.to_string().contains("link"), "{e}");
        assert_eq!(mode(&real), 0o755, "the link's target is left alone");
        let file = t.path().join("file");
        std::fs::write(&file, b"").unwrap();
        set_mode(&file, 0o644);
        let e = add_group_write(&file, me()).unwrap_err();
        assert!(matches!(e, HostError::Refused { .. }), "{e}");
        assert_eq!(mode(&file), 0o644);
        assert!(add_group_write(&t.path().join("gone"), me()).is_err());
        assert!(check_own_folder(&link, me()).is_err());
    }

    #[test]
    fn a_folder_that_another_user_owns_is_refused_and_nothing_changes() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        std::fs::create_dir(&d).unwrap();
        set_mode(&d, 0o755);
        for check in [
            add_group_write(&d, me() + 1).map(drop),
            check_own_folder(&d, me() + 1),
        ] {
            let e = check.unwrap_err();
            assert!(matches!(e, HostError::Refused { .. }), "{e}");
            assert!(e.to_string().contains("owned"), "{e}");
        }
        assert_eq!(mode(&d), 0o755);
        check_own_folder(&d, me()).unwrap();
        assert_eq!(mode(&d), 0o755, "checking changes nothing");
    }

    #[test]
    fn a_mount_point_is_a_folder_0755_or_an_empty_file_0644() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("node_modules");
        assert!(create_mount_point(&d, KindName::Directory).unwrap());
        assert!(d.is_dir());
        assert_eq!(mode(&d), 0o755);
        let f = t.path().join(".env");
        assert!(create_mount_point(&f, KindName::File).unwrap());
        assert!(f.is_file());
        assert_eq!(std::fs::metadata(&f).unwrap().len(), 0);
        assert_eq!(mode(&f), 0o644);
    }

    #[test]
    fn a_mount_point_whose_parent_is_missing_is_refused_and_nothing_is_made() {
        let t = tempfile::tempdir().unwrap();
        for kind in [KindName::Directory, KindName::File] {
            let p = t.path().join("gone/deeper/x");
            let e = create_mount_point(&p, kind).unwrap_err();
            let text = e.to_string();
            assert!(text.contains("deeper/x"), "{text}");
            assert!(text.contains("parent"), "{text}");
        }
        assert!(!t.path().join("gone").exists());
    }

    #[test]
    fn an_existing_mount_point_of_the_right_kind_is_kept_as_it_is() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        std::fs::create_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(d.join("inside"), b"user data").unwrap();
        assert!(!create_mount_point(&d, KindName::Directory).unwrap());
        assert_eq!(mode(&d), 0o700);
        let f = t.path().join("f");
        std::fs::write(&f, b"user data").unwrap();
        assert!(!create_mount_point(&f, KindName::File).unwrap());
        assert_eq!(std::fs::read(&f).unwrap(), b"user data");
    }

    #[test]
    fn a_mount_point_of_the_other_kind_or_a_link_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        std::fs::write(&f, b"").unwrap();
        let e = create_mount_point(&f, KindName::Directory).unwrap_err();
        assert!(matches!(e, HostError::Refused { .. }), "{e}");
        let d = t.path().join("d");
        std::fs::create_dir(&d).unwrap();
        let e = create_mount_point(&d, KindName::File).unwrap_err();
        assert!(matches!(e, HostError::Refused { .. }), "{e}");
        let link = t.path().join("link");
        symlink(&d, &link).unwrap();
        for kind in [KindName::Directory, KindName::File] {
            let e = create_mount_point(&link, kind).unwrap_err();
            assert!(e.to_string().contains("symbolic link"), "{e}");
        }
    }
}

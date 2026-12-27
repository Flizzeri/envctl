//! The file work of the own-file hook. Linux only: it walks the path with
//! `O_PATH` directory descriptors.

use std::fs::File;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, Stat, Timespec, Timestamps, fchmod, fstat, futimens, open,
    openat, renameat, statat, unlinkat,
};
use rustix::io::Errno;

use super::{Left, hook_path, mount_depth, parse_workspace, split_path};

fn left<T>(why: impl Into<String>) -> Result<T, Left> {
    Err(Left(why.into()))
}

/// The whole hook: the input, the mounts file at `workspace_json`, and the
/// owner it acts on. A missing or invalid mounts file means no file is
/// acted on.
pub fn handle(input: &[u8], workspace_json: &Path, claude_uid: u32) -> Result<(), Left> {
    let path = hook_path(input)?;
    let bytes = match std::fs::read(workspace_json) {
        Ok(bytes) => bytes,
        Err(e) => return left(format!("cannot read {} ({e})", workspace_json.display())),
    };
    let writable = parse_workspace(&bytes)?;
    copy_over(&path, &writable, claude_uid)
}

/// Copies the file at `path` over itself.
pub fn copy_over(path: &str, writable: &[String], claude_uid: u32) -> Result<(), Left> {
    copy_over_with(path, writable, claude_uid, &mut || {})
}

/// As [`copy_over`], calling `after_copy` once the copy is written and
/// before the file is checked again. For tests that change the file there.
pub fn copy_over_with(
    path: &str,
    writable: &[String],
    claude_uid: u32,
    after_copy: &mut dyn FnMut(),
) -> Result<(), Left> {
    let parts = split_path(path)?;
    let Some(depth) = mount_depth(writable, &parts) else {
        return left("path is not under a writable workspace mount");
    };
    let (name, folders) = match parts.split_last() {
        Some(split) => split,
        None => return left("path is empty"),
    };

    // Walk from the root, one folder at a time, never following a link.
    let dir_flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let mut dir = match open("/", dir_flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) => return left(format!("cannot open / ({e})")),
    };
    let mut mount_dev = None;
    for (i, folder) in folders.iter().enumerate() {
        dir = match openat(&dir, *folder, dir_flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(e) => {
                return left(format!(
                    "cannot open directory {folder:?} without following links ({})",
                    e.kind()
                ));
            }
        };
        if i + 1 == depth {
            mount_dev = Some(stat_of(&dir)?.st_dev);
        }
    }
    let Some(mount_dev) = mount_dev else {
        return left("the mount root was not reached");
    };

    // O_NONBLOCK so a FIFO cannot block the open; the checks below refuse it.
    let src_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let src = match openat(&dir, *name, src_flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) => return left(format!("cannot open the file ({})", e.kind())),
    };
    let st = stat_of(&src)?;
    if !FileType::from_raw_mode(st.st_mode).is_file() {
        return left("not a regular file");
    }
    if st.st_uid != claude_uid {
        return left(format!("owned by uid {}, not {claude_uid}", st.st_uid));
    }
    if st.st_nlink != 1 {
        return left(format!("has {} links", st.st_nlink));
    }
    if st.st_dev != mount_dev {
        return left("on a different filesystem than the mount root");
    }

    let (dst, tmp) = create_temp(&dir, name)?;
    let result = copy_and_replace(&dir, name, &tmp, src, dst, &st, after_copy);
    if result.is_err() {
        // Best effort: the temporary file is ours, whatever happened.
        let _ = unlinkat(&dir, tmp.as_str(), AtFlags::empty());
    }
    result
}

fn stat_of(fd: &OwnedFd) -> Result<Stat, Left> {
    fstat(fd).or_else(|e| left(format!("cannot stat ({})", e.kind())))
}

/// A new file next to the original, with a name nobody else has.
fn create_temp(dir: &OwnedFd, name: &str) -> Result<(OwnedFd, String), Left> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    for attempt in 0..8u32 {
        let tmp = format!(
            ".{name}.envctl-own.{:x}{nanos:x}{attempt:x}",
            std::process::id()
        );
        match openat(dir, tmp.as_str(), flags, Mode::from_bits_truncate(0o600)) {
            Ok(fd) => return Ok((fd, tmp)),
            Err(Errno::EXIST) => {}
            Err(e) => {
                return left(format!(
                    "cannot create a temporary file next to it ({})",
                    e.kind()
                ));
            }
        }
    }
    left("cannot find a free name for a temporary file next to it")
}

fn copy_and_replace(
    dir: &OwnedFd,
    name: &str,
    tmp: &str,
    src: OwnedFd,
    dst: OwnedFd,
    st: &Stat,
    after_copy: &mut dyn FnMut(),
) -> Result<(), Left> {
    let io_err = |what: &str, e: io::Error| Left(format!("{what} ({e})"));
    let mut from = File::from(src);
    let mut to = File::from(dst);
    io::copy(&mut from, &mut to).map_err(|e| io_err("cannot copy the content", e))?;

    // The mode without setuid and setgid, then the times.
    let mode = Mode::from_bits_truncate(st.st_mode & 0o7777 & !0o6000);
    fchmod(to.as_fd(), mode).map_err(|e| Left(format!("cannot set the mode ({})", e.kind())))?;
    let times = Timestamps {
        last_access: Timespec {
            tv_sec: st.st_atime as _,
            tv_nsec: st.st_atime_nsec as _,
        },
        last_modification: Timespec {
            tv_sec: st.st_mtime as _,
            tv_nsec: st.st_mtime_nsec as _,
        },
    };
    futimens(to.as_fd(), &times)
        .map_err(|e| Left(format!("cannot set the times ({})", e.kind())))?;

    after_copy();

    // Still the file that was copied, and not a link put in its place?
    match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(now) if (now.st_dev, now.st_ino) == (st.st_dev, st.st_ino) => {}
        _ => return left("the file changed while it was being copied"),
    }
    renameat(dir, tmp, dir, name)
        .map_err(|e| Left(format!("cannot put the copy in place ({})", e.kind())))
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File, FileTimes};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime};

    use super::*;

    /// A temporary "mount" (`work`) and the uid that plays `claude`.
    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        mount: PathBuf,
        uid: u32,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let mount = root.join("work");
            fs::create_dir(&mount).unwrap();
            let uid = fs::metadata(&mount).unwrap().uid();
            Fixture {
                _dir: dir,
                root,
                mount,
                uid,
            }
        }

        fn writable(&self) -> Vec<String> {
            vec![self.mount.to_str().unwrap().to_string()]
        }

        fn file(&self, name: &str, content: &[u8]) -> PathBuf {
            let p = self.mount.join(name);
            fs::write(&p, content).unwrap();
            p
        }

        fn own(&self, path: &Path) -> Result<(), Left> {
            copy_over(path.to_str().unwrap(), &self.writable(), self.uid)
        }

        fn names(&self, dir: &Path) -> Vec<String> {
            let mut n: Vec<String> = fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            n.sort();
            n
        }
    }

    fn ino(p: &Path) -> u64 {
        fs::symlink_metadata(p).unwrap().ino()
    }

    fn why(r: Result<(), Left>) -> String {
        match r {
            Ok(()) => panic!("the file was acted on"),
            Err(Left(w)) => w,
        }
    }

    #[test]
    fn a_file_is_copied_over_itself_keeping_content_mode_and_times() {
        let f = Fixture::new();
        let p = f.file("a.txt", b"hello\nworld\n");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o750)).unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::new(1_500_000_000, 123_456_789);
        let old_a = SystemTime::UNIX_EPOCH + Duration::new(1_400_000_000, 987_654_321);
        File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_times(FileTimes::new().set_accessed(old_a).set_modified(old))
            .unwrap();
        let before = fs::metadata(&p).unwrap();

        f.own(&p).unwrap();

        let after = fs::metadata(&p).unwrap();
        assert_ne!(
            after.ino(),
            before.ino(),
            "the file was not replaced by a copy"
        );
        assert_eq!(after.mode() & 0o7777, 0o750);
        assert_eq!(after.modified().unwrap(), old);
        assert_eq!(after.accessed().unwrap(), old_a);
        assert_eq!(after.nlink(), 1);
        assert_eq!(fs::read(&p).unwrap(), b"hello\nworld\n");
        assert_eq!(f.names(&f.mount), ["a.txt"], "a temporary file was left");
    }

    #[test]
    fn a_large_file_is_copied_whole() {
        let f = Fixture::new();
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        let p = f.file("big.bin", &data);
        f.own(&p).unwrap();
        assert_eq!(fs::read(&p).unwrap(), data);
    }

    #[test]
    fn an_empty_file_is_copied() {
        let f = Fixture::new();
        let p = f.file("empty", b"");
        let i = ino(&p);
        f.own(&p).unwrap();
        assert_ne!(ino(&p), i);
        assert_eq!(fs::read(&p).unwrap(), b"");
    }

    #[test]
    fn a_file_in_nested_folders_is_copied() {
        let f = Fixture::new();
        let dir = f.mount.join("a/b");
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("c.txt");
        fs::write(&p, "x").unwrap();
        let i = ino(&p);
        f.own(&p).unwrap();
        assert_ne!(ino(&p), i);
    }

    #[test]
    fn setuid_and_setgid_are_dropped() {
        let f = Fixture::new();
        let p = f.file("tool", b"#!/bin/sh\n");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o6755)).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().mode() & 0o7777, 0o6755);
        f.own(&p).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().mode() & 0o7777, 0o755);
    }

    #[test]
    fn a_path_through_a_symlinked_folder_is_left_alone() {
        let f = Fixture::new();
        let real = f.mount.join("real");
        fs::create_dir(&real).unwrap();
        let p = real.join("f");
        fs::write(&p, "x").unwrap();
        symlink(&real, f.mount.join("link")).unwrap();
        let i = ino(&p);
        let w = why(f.own(&f.mount.join("link/f")));
        assert!(w.contains("cannot open directory"), "{w}");
        assert_eq!(ino(&p), i);
    }

    #[test]
    fn a_mount_that_is_itself_a_symlink_is_left_alone() {
        let f = Fixture::new();
        let real = f.root.join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("f"), "x").unwrap();
        let link = f.root.join("link");
        symlink(&real, &link).unwrap();
        let writable = vec![link.to_str().unwrap().to_string()];
        let i = ino(&real.join("f"));
        let w = why(copy_over(
            link.join("f").to_str().unwrap(),
            &writable,
            f.uid,
        ));
        assert!(w.contains("cannot open directory"), "{w}");
        assert_eq!(ino(&real.join("f")), i);
    }

    #[test]
    fn a_symlink_as_the_file_is_left_alone() {
        let f = Fixture::new();
        let target = f.file("target", b"x");
        let link = f.mount.join("ln");
        symlink(&target, &link).unwrap();
        let i = ino(&target);
        let w = why(f.own(&link));
        assert!(w.contains("cannot open the file"), "{w}");
        assert_eq!(ino(&target), i);
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn a_hard_linked_file_is_left_alone() {
        let f = Fixture::new();
        let p = f.file("a", b"x");
        fs::hard_link(&p, f.mount.join("b")).unwrap();
        let i = ino(&p);
        let w = why(f.own(&p));
        assert!(w.contains("links"), "{w}");
        assert_eq!(ino(&p), i);
        assert_eq!(f.names(&f.mount), ["a", "b"]);
    }

    #[test]
    fn a_fifo_is_left_alone_without_blocking() {
        use rustix::fs::{CWD, FileType, Mode, mknodat};
        let f = Fixture::new();
        let p = f.mount.join("pipe");
        mknodat(CWD, &p, FileType::Fifo, Mode::from_bits_truncate(0o600), 0).unwrap();
        let (tx, rx) = mpsc::channel();
        let path = p.to_str().unwrap().to_string();
        let writable = f.writable();
        let uid = f.uid;
        std::thread::spawn(move || {
            let _ = tx.send(copy_over(&path, &writable, uid));
        });
        let r = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the hook blocked on a FIFO");
        assert!(why(r).contains("not a regular file"));
        assert_eq!(f.names(&f.mount), ["pipe"]);
    }

    #[test]
    fn a_folder_is_left_alone() {
        let f = Fixture::new();
        fs::create_dir(f.mount.join("d")).unwrap();
        assert!(why(f.own(&f.mount.join("d"))).contains("not a regular file"));
    }

    #[test]
    fn a_file_owned_by_another_uid_is_left_alone() {
        let f = Fixture::new();
        let p = f.file("a", b"x");
        let i = ino(&p);
        let r = copy_over(p.to_str().unwrap(), &f.writable(), f.uid + 1);
        assert!(why(r).contains("owned by uid"));
        assert_eq!(ino(&p), i);
    }

    #[test]
    fn a_path_outside_the_writable_mounts_is_left_alone() {
        let f = Fixture::new();
        let other = f.root.join("other");
        fs::create_dir(&other).unwrap();
        let p = other.join("a");
        fs::write(&p, "x").unwrap();
        let sibling = f.root.join("work2");
        fs::create_dir(&sibling).unwrap();
        fs::write(sibling.join("a"), "x").unwrap();
        let (i, j) = (ino(&p), ino(&sibling.join("a")));
        assert!(why(f.own(&p)).contains("not under a writable"));
        assert!(why(f.own(&sibling.join("a"))).contains("not under a writable"));
        assert!(why(copy_over(p.to_str().unwrap(), &[], f.uid)).contains("not under a writable"));
        assert_eq!((ino(&p), ino(&sibling.join("a"))), (i, j));
    }

    #[test]
    fn the_mount_itself_is_left_alone() {
        let f = Fixture::new();
        assert!(why(f.own(&f.mount)).contains("not under a writable"));
    }

    #[test]
    fn paths_that_are_not_plain_are_left_alone() {
        let f = Fixture::new();
        fs::create_dir(f.mount.join("sub")).unwrap();
        let p = f.file("a", b"x");
        let i = ino(&p);
        let m = f.mount.to_str().unwrap();
        for path in [
            format!("{m}/sub/../a"),
            format!("{m}/./a"),
            format!("{m}//a"),
            format!("{m}/a/"),
            format!("{m}/a/."),
            "a".to_string(),
            "./a".to_string(),
            format!("{}/a", m.trim_start_matches('/')),
            String::new(),
            "/".to_string(),
            format!("{m}/a\0"),
        ] {
            let r = copy_over(&path, &f.writable(), f.uid);
            assert!(r.is_err(), "{path:?} was acted on");
            assert_eq!(ino(&p), i, "{path:?}");
        }
        assert_eq!(f.names(&f.mount), ["a", "sub"]);
    }

    #[test]
    fn a_file_replaced_during_the_copy_is_left_alone() {
        let f = Fixture::new();
        let p = f.file("a", b"original");
        let other = f.file("incoming", b"swapped in");
        let incoming = ino(&other);
        let mut swapped = false;
        let r = copy_over_with(p.to_str().unwrap(), &f.writable(), f.uid, &mut || {
            fs::rename(&other, &p).unwrap();
            swapped = true;
        });
        assert!(swapped, "the hook point was not reached");
        assert!(why(r).contains("changed while"));
        assert_eq!(fs::read(&p).unwrap(), b"swapped in");
        assert_eq!(ino(&p), incoming);
        assert_eq!(f.names(&f.mount), ["a"], "a temporary file was left");
    }

    #[test]
    fn a_file_swapped_for_a_symlink_during_the_copy_is_left_alone() {
        let f = Fixture::new();
        let p = f.file("a", b"original");
        let secret = f.root.join("secret");
        fs::write(&secret, "s").unwrap();
        let r = copy_over_with(p.to_str().unwrap(), &f.writable(), f.uid, &mut || {
            fs::remove_file(&p).unwrap();
            symlink(&secret, &p).unwrap();
        });
        assert!(why(r).contains("changed while"));
        assert!(fs::symlink_metadata(&p).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&secret).unwrap(), b"s");
        assert_eq!(f.names(&f.mount), ["a"]);
    }

    #[test]
    fn a_missing_file_is_left_alone() {
        let f = Fixture::new();
        assert!(why(f.own(&f.mount.join("nope"))).contains("cannot open the file"));
    }

    // ---- the whole hook ----

    fn hook(tool: &str, key: &str, path: &Path) -> Vec<u8> {
        serde_json::json!({"tool_name": tool, "tool_input": {key: path}})
            .to_string()
            .into_bytes()
    }

    fn config(f: &Fixture, body: &str) -> PathBuf {
        let p = f.root.join("workspace.json");
        fs::write(&p, body).unwrap();
        p
    }

    fn good_config(f: &Fixture) -> PathBuf {
        let body = serde_json::json!({"schema": 1, "writable": f.writable()});
        config(f, &body.to_string())
    }

    #[test]
    fn the_hook_acts_on_a_write() {
        let f = Fixture::new();
        let p = f.file("a", b"x");
        let i = ino(&p);
        handle(&hook("Write", "file_path", &p), &good_config(&f), f.uid).unwrap();
        assert_ne!(ino(&p), i);
    }

    #[test]
    fn the_hook_uses_notebook_path_for_notebook_edit() {
        let f = Fixture::new();
        let p = f.file("n.ipynb", b"{}");
        let i = ino(&p);
        let cfg = good_config(&f);
        assert!(handle(&hook("NotebookEdit", "file_path", &p), &cfg, f.uid).is_err());
        assert_eq!(ino(&p), i);
        handle(&hook("NotebookEdit", "notebook_path", &p), &cfg, f.uid).unwrap();
        assert_ne!(ino(&p), i);
    }

    #[test]
    fn invalid_hook_input_is_left_alone() {
        let f = Fixture::new();
        let p = f.file("a", b"x");
        let i = ino(&p);
        let cfg = good_config(&f);
        for input in [
            &b""[..],
            b"nope",
            b"[]",
            b"{}",
            br#"{"tool_name":"Write","tool_input":{"file_path":3}}"#,
        ] {
            assert!(handle(input, &cfg, f.uid).is_err());
        }
        assert_eq!(ino(&p), i);
    }

    #[test]
    fn a_missing_or_invalid_mounts_file_means_nothing_is_acted_on() {
        let f = Fixture::new();
        let p = f.file("a", b"x");
        let i = ino(&p);
        let input = hook("Write", "file_path", &p);
        let m = f.mount.to_str().unwrap();
        assert!(handle(&input, &f.root.join("missing.json"), f.uid).is_err());
        for body in [
            "".to_string(),
            "nope".to_string(),
            format!(r#"{{"schema":2,"writable":["{m}"]}}"#),
            format!(r#"{{"schema":1,"writable":["{m}"],"extra":true}}"#),
            format!(r#"{{"schema":1,"writable":["{m}/"]}}"#),
            r#"{"schema":1,"writable":["work"]}"#.to_string(),
            r#"{"schema":1,"writable":[]}"#.to_string(),
        ] {
            assert!(handle(&input, &config(&f, &body), f.uid).is_err(), "{body}");
        }
        assert_eq!(ino(&p), i);
    }

    #[test]
    fn a_mounts_file_that_is_a_directory_means_nothing_is_acted_on() {
        let f = Fixture::new();
        let p = f.file("a", b"x");
        assert!(handle(&hook("Write", "file_path", &p), &f.root, f.uid).is_err());
    }
}

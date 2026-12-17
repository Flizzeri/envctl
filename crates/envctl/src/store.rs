//! An environment's folder in the state folder: its lock, the record of
//! what was applied (`applied.json`) and the saved plan (`plan.json`).
//! See "Where envctl keeps its files" and `envctl plan` in `docs/cli.md`.

use crate::desired::{Desired, SCHEMA};
use crate::dirs::{FolderError, check_folder};
use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    Folder(#[from] FolderError),
    #[error(
        "another envctl command holds the lock `{}`; refused, because another plan or apply is running for this environment",
        path.display()
    )]
    Busy { path: PathBuf },
    #[error("`{}` {reason}; refused, because envctl does not guess what was applied", path.display())]
    BadRecord { path: PathBuf, reason: String },
    #[error("cannot {action} `{}`: {source}", path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
}

/// An environment's folder, with its lock held until this is dropped.
#[derive(Debug)]
pub struct Locked {
    dir: PathBuf,
    _lock: File,
}

/// Create (mode 0700) what is missing of `<state>/<name>`, check it, and
/// take the environment's lock without waiting.
pub fn open(state: &Path, name: &str, uid: u32) -> Result<Locked, StoreError> {
    // An existing state folder is checked before anything is made in it.
    check_folder(state, "state folder", uid)?;
    let dir = state.join(name);
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(io("create", &dir))?;
    check_folder(state, "state folder", uid)?;
    check_folder(&dir, "environment's state folder", uid)?;

    let lock_path = dir.join("lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .map_err(io("open", &lock_path))?;
    match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Locked { dir, _lock: lock }),
        Err(Errno::WOULDBLOCK) => Err(StoreError::Busy { path: lock_path }),
        Err(e) => Err(StoreError::Io {
            action: "lock",
            path: lock_path,
            source: e.into(),
        }),
    }
}

fn io<'a>(action: &'static str, path: &'a Path) -> impl FnOnce(std::io::Error) -> StoreError + 'a {
    move |source| StoreError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}

/// The most of a record that is read.
const MAX_RECORD_BYTES: u64 = 4 * 1024 * 1024;

impl Locked {
    pub fn plan_path(&self) -> PathBuf {
        self.dir.join("plan.json")
    }

    /// The record of what was applied, if there is one. It must be a
    /// regular file of this schema and this environment.
    pub fn read_applied(&self, name: &str) -> Result<Option<Desired>, StoreError> {
        let path = self.dir.join("applied.json");
        let bad = |reason: String| StoreError::BadRecord {
            path: path.clone(),
            reason,
        };
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() => {}
            Ok(_) => return Err(bad("is not a regular file".into())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io("inspect", &path)(e)),
        }
        let mut bytes = Vec::new();
        File::open(&path)
            .and_then(|f| f.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes))
            .map_err(io("read", &path))?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(bad(format!("is larger than {MAX_RECORD_BYTES} bytes")));
        }
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| bad(format!("is not valid JSON ({e})")))?;
        match value.get("schema").and_then(serde_json::Value::as_u64) {
            Some(s) if s == u64::from(SCHEMA) => {}
            Some(s) => {
                return Err(bad(format!(
                    "has schema {s}, but this envctl reads schema {SCHEMA}"
                )));
            }
            None => return Err(bad("has no `schema` number".into())),
        }
        let record: Desired = serde_json::from_value(value)
            .map_err(|e| bad(format!("is not a valid record ({e})")))?;
        if record.name != name {
            return Err(bad(format!(
                "records the environment `{}`, not `{name}`",
                record.name
            )));
        }
        Ok(Some(record))
    }

    /// Write `plan.json` atomically, mode 0600, and return its path.
    pub fn save_plan(&self, desired: &Desired) -> Result<PathBuf, StoreError> {
        let path = self.plan_path();
        let tmp = self.dir.join(".plan.json.tmp");
        let mut text = serde_json::to_vec_pretty(desired).map_err(|e| StoreError::Io {
            action: "serialize the plan for",
            path: path.clone(),
            source: e.into(),
        })?;
        text.push(b'\n');
        // The lock is held, so a leftover can only be from a crash.
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(io("remove", &tmp)(e));
            }
            _ => {}
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(io("create", &tmp))?;
        file.write_all(&text)
            .and_then(|()| file.sync_all())
            .map_err(io("write", &tmp))?;
        std::fs::rename(&tmp, &path).map_err(io("rename into place", &path))?;
        File::open(&self.dir)
            .and_then(|d| d.sync_all())
            .map_err(io("sync", &self.dir))?;
        Ok(path)
    }

    /// Delete `plan.json`, if there is one. Returns whether there was.
    pub fn delete_plan(&self) -> Result<bool, StoreError> {
        let path = self.plan_path();
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io("delete", &path)(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::sample;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn uid() -> u32 {
        rustix::process::getuid().as_raw()
    }

    fn mode_of(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().mode() & 0o7777
    }

    fn set_mode(p: &Path, m: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    }

    fn state() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let state = t.path().join("a/b/envctl");
        (t, state)
    }

    #[test]
    fn open_creates_missing_folders_privately_and_the_lock_file() {
        let (_t, state) = state();
        let l = open(&state, "proj", uid()).unwrap();
        for p in [&state, &state.join("proj"), state.parent().unwrap()] {
            assert_eq!(mode_of(p), 0o700, "{}", p.display());
        }
        assert_eq!(mode_of(&state.join("proj/lock")), 0o600);
        drop(l);
    }

    #[test]
    fn open_refuses_unsafe_existing_folders() {
        let (_t, state) = state();
        std::fs::create_dir_all(state.join("proj")).unwrap();
        set_mode(&state.join("proj"), 0o770);
        set_mode(&state, 0o700);
        let e = open(&state, "proj", uid()).unwrap_err();
        assert!(matches!(e, StoreError::Folder(_)), "{e}");

        set_mode(&state.join("proj"), 0o700);
        set_mode(&state, 0o777);
        let e = open(&state, "proj", uid()).unwrap_err();
        assert!(matches!(e, StoreError::Folder(_)), "{e}");

        set_mode(&state, 0o700);
        let e = open(&state, "proj", uid().wrapping_add(1)).unwrap_err();
        assert!(matches!(e, StoreError::Folder(_)), "{e}");
    }

    #[test]
    fn a_held_lock_refuses_a_second_open_until_it_is_released() {
        let (_t, state) = state();
        let first = open(&state, "proj", uid()).unwrap();
        let e = open(&state, "proj", uid()).unwrap_err();
        assert!(matches!(e, StoreError::Busy { .. }), "{e}");
        assert!(e.to_string().contains("another plan or apply"), "{e}");
        // Another environment has its own lock.
        open(&state, "other", uid()).unwrap();
        drop(first);
        open(&state, "proj", uid()).unwrap();
    }

    #[test]
    fn save_plan_writes_atomically_with_mode_0600_and_round_trips() {
        let (_t, state) = state();
        let l = open(&state, "proj", uid()).unwrap();
        let path = l.save_plan(&sample()).unwrap();
        assert_eq!(path, state.join("proj/plan.json"));
        assert_eq!(mode_of(&path), 0o600);
        let back: Desired = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(back, sample());
        // Overwrites, and leaves no temporary file behind.
        let mut other = sample();
        other.proxy.allow.clear();
        l.save_plan(&other).unwrap();
        let back: Desired = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(back, other);
        let names: Vec<_> = std::fs::read_dir(state.join("proj"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(
            names.iter().all(|n| n == "plan.json" || n == "lock"),
            "{names:?}"
        );
    }

    #[test]
    fn delete_plan_removes_it_and_is_fine_without_one() {
        let (_t, state) = state();
        let l = open(&state, "proj", uid()).unwrap();
        assert!(!l.delete_plan().unwrap());
        l.save_plan(&sample()).unwrap();
        assert!(l.delete_plan().unwrap());
        assert!(!l.plan_path().exists());
    }

    fn applied_with(text: &str) -> (tempfile::TempDir, Locked) {
        let (t, state) = state();
        let l = open(&state, "proj", uid()).unwrap();
        std::fs::write(state.join("proj/applied.json"), text).unwrap();
        (t, l)
    }

    #[test]
    fn no_record_reads_as_none_and_a_good_one_as_itself() {
        let (_t, state) = state();
        let l = open(&state, "proj", uid()).unwrap();
        assert_eq!(l.read_applied("proj").unwrap(), None);
        let text = serde_json::to_string(&sample()).unwrap();
        std::fs::write(state.join("proj/applied.json"), text).unwrap();
        assert_eq!(l.read_applied("proj").unwrap(), Some(sample()));
    }

    #[test]
    fn a_bad_record_is_refused() {
        for text in ["", "not json", "{}", "[1]"] {
            let (_t, l) = applied_with(text);
            let e = l.read_applied("proj").unwrap_err();
            assert!(matches!(e, StoreError::BadRecord { .. }), "{text}: {e}");
            assert!(e.to_string().contains("applied.json"), "{e}");
        }
    }

    #[test]
    fn a_record_of_another_schema_or_name_is_refused() {
        let mut d = sample();
        d.schema = 2;
        let (_t, l) = applied_with(&serde_json::to_string(&d).unwrap());
        let e = l.read_applied("proj").unwrap_err();
        assert!(e.to_string().contains("schema"), "{e}");

        let mut d = sample();
        d.name = "other".into();
        let (_t, l) = applied_with(&serde_json::to_string(&d).unwrap());
        let e = l.read_applied("proj").unwrap_err();
        assert!(e.to_string().contains("other"), "{e}");
    }

    #[test]
    fn an_unreadable_or_symlinked_record_is_refused() {
        let (_t, l) = applied_with(&serde_json::to_string(&sample()).unwrap());
        let p = l.dir.join("applied.json");
        if !crate::testutil::skip_as_root("an_unreadable_or_symlinked_record_is_refused") {
            set_mode(&p, 0o000);
            let e = l.read_applied("proj").unwrap_err();
            assert!(matches!(e, StoreError::Io { .. }), "{e}");
        }
        std::fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink(l.dir.join("lock"), &p).unwrap();
        let e = l.read_applied("proj").unwrap_err();
        assert!(matches!(e, StoreError::BadRecord { .. }), "{e}");
    }
}

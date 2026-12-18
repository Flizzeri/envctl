//! An environment's folder in the state folder: its lock, the record of
//! what was applied (`applied.json`) and the saved plan (`plan.json`).
//! See "Where envctl keeps its files" and `envctl plan` in `docs/cli.md`.

use crate::desired::{Applied, Desired, SCHEMA};
use crate::dirs::{FolderError, check_folder};
use crate::hostwrite::{HostError, write_atomic};
use envctl_config::Name;
use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    Folder(#[from] FolderError),
    #[error(
        "another envctl command is working on environment `{name}`; try again when it finishes"
    )]
    Busy { name: String, path: PathBuf },
    #[error("`{}` {reason}; refused, because envctl does not guess what was applied", path.display())]
    BadRecord { path: PathBuf, reason: String },
    #[error("{0}")]
    Host(#[from] HostError),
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
        Err(Errno::WOULDBLOCK) => Err(StoreError::Busy {
            name: name.to_owned(),
            path: lock_path,
        }),
        Err(e) => Err(StoreError::Io {
            action: "lock",
            path: lock_path,
            source: e.into(),
        }),
    }
}

/// Every environment's record of what was applied, sorted by name: each
/// folder of `state` that holds an `applied.json`. A record that cannot be
/// trusted refuses, naming the environment, because the SSH entries are
/// written from them.
pub fn applied_records(state: &Path, uid: u32) -> Result<Vec<Desired>, StoreError> {
    let entries = std::fs::read_dir(state).map_err(io("list", state))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(io("list", state))?;
        // Only real folders: a file or a link is not an environment.
        if entry
            .file_type()
            .map_err(io("inspect", &entry.path()))?
            .is_dir()
        {
            names.push(entry.file_name());
        }
    }
    names.sort();
    let mut records = Vec::new();
    for name in names {
        let dir = state.join(&name);
        let file = dir.join("applied.json");
        match std::fs::symlink_metadata(&file) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(io("inspect", &file)(e)),
        }
        // Whoever can write here can write the record, and the record
        // decides what goes into `ssh_config`.
        check_folder(&dir, "environment's state folder", uid)?;
        let name = name.to_string_lossy();
        if let Err(e) = Name::new(&name) {
            return Err(StoreError::BadRecord {
                path: file,
                reason: format!(
                    "belongs to a folder whose name `{name}` is not an environment name ({e})"
                ),
            });
        }
        if let Some(record) = read_record::<Applied>(&file, &name, |a| &a.desired, true)? {
            records.push(record.desired);
        }
    }
    Ok(records)
}

/// The record of `name`, read without the lock, for a command that only
/// looks (`status`): `None` when there is none. The folder is held to the
/// same rule as for [`applied_records`], because a record decides what
/// `status` tells.
pub fn read_applied_at(state: &Path, name: &str, uid: u32) -> Result<Option<Applied>, StoreError> {
    let dir = state.join(name);
    let file = dir.join("applied.json");
    match std::fs::symlink_metadata(&file) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io("inspect", &file)(e)),
    }
    check_folder(&dir, "environment's state folder", uid)?;
    read_record(&file, name, |a: &Applied| &a.desired, true)
}

/// Whether `name` has a saved plan waiting, without the lock.
pub fn plan_waiting(state: &Path, name: &str) -> Result<bool, StoreError> {
    let file = state.join(name).join("plan.json");
    match std::fs::symlink_metadata(&file) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io("inspect", &file)(e)),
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

/// The record or plan in `path`, which must be a regular file of this
/// schema, for the environment `name`. `None` when there is no file.
fn read_record<T: serde::de::DeserializeOwned>(
    path: &Path,
    name: &str,
    desired_of: fn(&T) -> &Desired,
    needs_source: bool,
) -> Result<Option<T>, StoreError> {
    let bad = |reason: String| StoreError::BadRecord {
        path: path.to_path_buf(),
        reason,
    };
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Err(bad("is not a regular file".into())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io("inspect", path)(e)),
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes))
        .map_err(io("read", path))?;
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
    if needs_source && value.get("source").is_none() {
        return Err(bad(format!(
            "has no `source` (the text of the environment file), because an older envctl wrote it; run `envctl plan {name}` and `envctl apply {name}` again"
        )));
    }
    let record: T =
        serde_json::from_value(value).map_err(|e| bad(format!("is not a valid record ({e})")))?;
    if desired_of(&record).name != name {
        return Err(bad(format!(
            "records the environment `{}`, not `{name}`",
            desired_of(&record).name
        )));
    }
    Ok(Some(record))
}

impl Locked {
    pub fn plan_path(&self) -> PathBuf {
        self.dir.join("plan.json")
    }

    /// The record of what was applied, if there is one. It must be a
    /// regular file of this schema and this environment.
    pub fn read_applied(&self, name: &str) -> Result<Option<Applied>, StoreError> {
        read_record(
            &self.dir.join("applied.json"),
            name,
            |a: &Applied| &a.desired,
            true,
        )
    }

    /// The saved plan, if there is one: a regular file of this schema and
    /// this environment, as a record is.
    pub fn read_plan(&self, name: &str) -> Result<Option<Applied>, StoreError> {
        read_record(&self.plan_path(), name, |p: &Applied| &p.desired, true)
    }

    /// Write `plan.json` atomically, mode 0600, and return its path.
    pub fn save_plan(&self, plan: &Applied) -> Result<PathBuf, StoreError> {
        self.write_json("plan.json", plan)
    }

    /// Write `applied.json` atomically, mode 0600, and return its path.
    pub fn write_applied(&self, record: &Applied) -> Result<PathBuf, StoreError> {
        self.write_json("applied.json", record)
    }

    fn write_json(&self, file: &str, value: &impl serde::Serialize) -> Result<PathBuf, StoreError> {
        let path = self.dir.join(file);
        let mut text = serde_json::to_vec_pretty(value).map_err(|e| StoreError::Io {
            action: "serialize",
            path: path.clone(),
            source: e.into(),
        })?;
        text.push(b'\n');
        write_atomic(&path, &text, 0o600)?;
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
    use crate::testutil::{sample, sample_applied};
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

    fn applied_of(desired: Desired) -> Applied {
        Applied {
            desired,
            source: "envctl = 1\n".into(),
        }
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
        assert!(e.to_string().contains("another envctl command is working on environment `proj`; try again when it finishes"), "{e}");
        // Another environment has its own lock.
        open(&state, "other", uid()).unwrap();
        drop(first);
        open(&state, "proj", uid()).unwrap();
    }

    #[test]
    fn save_plan_writes_atomically_with_mode_0600_and_round_trips() {
        let (_t, state) = state();
        let l = open(&state, "proj", uid()).unwrap();
        let path = l.save_plan(&sample_applied()).unwrap();
        assert_eq!(path, state.join("proj/plan.json"));
        assert_eq!(mode_of(&path), 0o600);
        let back: Applied = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(back, sample_applied());
        // Overwrites, and leaves no temporary file behind.
        let mut other = sample_applied();
        other.desired.proxy.allow.clear();
        l.save_plan(&other).unwrap();
        let back: Applied = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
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
        l.save_plan(&sample_applied()).unwrap();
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
        let text = serde_json::to_string(&sample_applied()).unwrap();
        std::fs::write(state.join("proj/applied.json"), text).unwrap();
        assert_eq!(l.read_applied("proj").unwrap(), Some(sample_applied()));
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
    fn a_record_without_source_is_refused_and_says_to_plan_and_apply_again() {
        let mut v = serde_json::to_value(sample_applied()).unwrap();
        v.as_object_mut().unwrap().remove("source");
        let (_t, l) = applied_with(&v.to_string());
        let e = l.read_applied("proj").unwrap_err();
        assert!(matches!(e, StoreError::BadRecord { .. }), "{e}");
        let text = e.to_string();
        assert!(
            text.contains("applied.json") && text.contains("source"),
            "{text}"
        );
        assert!(
            text.contains("envctl plan proj") && text.contains("envctl apply proj"),
            "{text}"
        );
        // The records listed for the SSH entries are held to the same rule.
        let (_t, state) = state();
        std::fs::create_dir_all(state.join("proj")).unwrap();
        set_mode(&state, 0o700);
        set_mode(&state.join("proj"), 0o700);
        std::fs::write(state.join("proj/applied.json"), v.to_string()).unwrap();
        let e = applied_records(&state, uid()).unwrap_err();
        assert!(e.to_string().contains("source"), "{e}");
    }

    #[test]
    fn the_files_text_is_kept_exactly() {
        let (_t, state) = state();
        let l = open(&state, "proj", uid()).unwrap();
        let mut record = sample_applied();
        record.source = "# a \"comment\"\r\nname = 'proj'\n\n\ttrailing  ".into();
        l.write_applied(&record).unwrap();
        assert_eq!(
            l.read_applied("proj").unwrap().unwrap().source,
            record.source
        );
    }
    #[test]
    fn a_record_of_another_schema_or_name_is_refused() {
        let mut d = sample();
        d.schema = 2;
        let (_t, l) = applied_with(&serde_json::to_string(&applied_of(d)).unwrap());
        let e = l.read_applied("proj").unwrap_err();
        assert!(e.to_string().contains("schema"), "{e}");

        let mut d = sample();
        d.name = "other".into();
        let (_t, l) = applied_with(&serde_json::to_string(&applied_of(d)).unwrap());
        let e = l.read_applied("proj").unwrap_err();
        assert!(e.to_string().contains("other"), "{e}");
    }

    #[test]
    fn an_unreadable_or_symlinked_record_is_refused() {
        let (_t, l) = applied_with(&serde_json::to_string(&sample_applied()).unwrap());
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

    #[test]
    fn the_saved_plan_reads_back_and_a_missing_or_bad_one_is_told_apart() {
        let (_t, state) = state();
        let l = open(&state, "proj", uid()).unwrap();
        assert_eq!(l.read_plan("proj").unwrap(), None);
        l.save_plan(&sample_applied()).unwrap();
        assert_eq!(l.read_plan("proj").unwrap(), Some(sample_applied()));
        // An applied record is not a plan.
        assert_eq!(l.read_applied("proj").unwrap(), None);

        std::fs::write(l.plan_path(), "not json").unwrap();
        let e = l.read_plan("proj").unwrap_err();
        assert!(matches!(e, StoreError::BadRecord { .. }), "{e}");
        assert!(e.to_string().contains("plan.json"), "{e}");

        let mut other = sample_applied();
        other.desired.name = "other".into();
        std::fs::write(l.plan_path(), serde_json::to_vec(&other).unwrap()).unwrap();
        let e = l.read_plan("proj").unwrap_err();
        assert!(e.to_string().contains("other"), "{e}");
    }

    #[test]
    fn write_applied_is_atomic_mode_0600_and_reads_back() {
        let (_t, state) = state();
        let l = open(&state, "proj", uid()).unwrap();
        let mut record = sample_applied();
        record.desired.volumes = Some([("/home/agent/.cache".to_owned(), 1)].into());
        let path = l.write_applied(&record).unwrap();
        assert_eq!(path, state.join("proj/applied.json"));
        assert_eq!(mode_of(&path), 0o600);
        assert_eq!(l.read_applied("proj").unwrap(), Some(record));
        l.write_applied(&sample_applied()).unwrap();
        assert_eq!(l.read_applied("proj").unwrap(), Some(sample_applied()));
        let names: Vec<_> = std::fs::read_dir(state.join("proj"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(
            names.iter().all(|n| n == "applied.json" || n == "lock"),
            "{names:?}"
        );
    }

    fn applied_in(state: &Path, name: &str) -> Desired {
        let mut d = sample();
        d.name = name.into();
        let dir = state.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        set_mode(&dir, 0o700);
        let record = serde_json::to_vec(&applied_of(d.clone())).unwrap();
        std::fs::write(dir.join("applied.json"), record).unwrap();
        d
    }

    #[test]
    fn every_record_is_listed_sorted_and_what_is_not_one_is_left_out() {
        let (_t, state) = state();
        std::fs::create_dir_all(&state).unwrap();
        set_mode(&state, 0o700);
        let b = applied_in(&state, "bravo");
        let a = applied_in(&state, "alpha");
        // An environment never applied, a file, and a link are not records.
        std::fs::create_dir(state.join("unapplied")).unwrap();
        std::fs::write(state.join("ssh_config"), "x").unwrap();
        std::os::unix::fs::symlink(state.join("alpha"), state.join("link")).unwrap();
        assert_eq!(applied_records(&state, uid()).unwrap(), [a, b]);
    }

    #[test]
    fn a_record_that_cannot_be_trusted_refuses_and_names_the_environment() {
        let (_t, state) = state();
        std::fs::create_dir_all(&state).unwrap();
        set_mode(&state, 0o700);
        applied_in(&state, "alpha");
        let bad = state.join("bravo");
        std::fs::create_dir(&bad).unwrap();
        set_mode(&bad, 0o700);
        std::fs::write(bad.join("applied.json"), "garbage").unwrap();
        let e = applied_records(&state, uid()).unwrap_err();
        assert!(e.to_string().contains("bravo"), "{e}");

        // A record that names another environment.
        let mut d = sample();
        d.name = "other".into();
        let record = serde_json::to_vec(&applied_of(d)).unwrap();
        std::fs::write(bad.join("applied.json"), record).unwrap();
        let e = applied_records(&state, uid()).unwrap_err();
        assert!(e.to_string().contains("bravo"), "{e}");

        // A folder others can write to: its record could be anyone's.
        applied_in(&state, "bravo");
        set_mode(&bad, 0o770);
        let e = applied_records(&state, uid()).unwrap_err();
        assert!(matches!(e, StoreError::Folder(_)), "{e}");
        assert!(e.to_string().contains("bravo"), "{e}");
    }

    #[test]
    fn a_record_whose_name_is_not_a_valid_name_refuses() {
        let (_t, state) = state();
        std::fs::create_dir_all(&state).unwrap();
        set_mode(&state, 0o700);
        applied_in(&state, "Bad Name");
        let e = applied_records(&state, uid()).unwrap_err();
        assert!(e.to_string().contains("Bad Name"), "{e}");
    }
}

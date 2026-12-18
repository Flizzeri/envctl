//! Finding and reading the environment file. See "Environment files" in
//! `docs/cli.md`.

use crate::dirs::{FolderError, check_folder};
use envctl_config::{MAX_INPUT_BYTES, Name};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// What the user typed: a path, or the name of an environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Path(PathBuf),
    Name(Name),
}

#[derive(Debug, thiserror::Error)]
pub enum LookupError {
    #[error("environment name `{given}` is refused: {reason}")]
    BadName { given: String, reason: String },
    #[error("environment file `{}` does not exist", path.display())]
    Missing { path: PathBuf },
    #[error("environment file `{}` is a symbolic link; refused", path.display())]
    Symlink { path: PathBuf },
    #[error("environment file `{}` is not a regular file; refused", path.display())]
    NotRegular { path: PathBuf },
    #[error("environment file `{}` is larger than {max} bytes; refused", path.display())]
    TooLarge { path: PathBuf, max: usize },
    #[error("environment file `{}` is not valid UTF-8; refused", path.display())]
    NotUtf8 { path: PathBuf },
    #[error("the file for `{asked}` says `name = \"{actual}\"`; refused")]
    NameMismatch { asked: String, actual: String },
    #[error("{0}")]
    Folder(#[from] FolderError),
    #[error("environment file `{}` is owned by user {owner}, not by you (user {uid}); refused, because its owner can rewrite the environment's limits", path.display())]
    WrongOwner { path: PathBuf, owner: u32, uid: u32 },
    #[error("environment file `{}` has mode {mode:04o}, which lets group or others write to it; refused, because whoever can write there can rewrite the environment's limits (fix: chmod go-w)", path.display())]
    Writable { path: PathBuf, mode: u32 },
    #[error("cannot read environment file `{}`: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl Target {
    /// An argument ending in `.toml` or containing `/` is a path;
    /// anything else is an environment name.
    pub fn classify(arg: &str) -> Result<Self, LookupError> {
        if arg.ends_with(".toml") || arg.contains('/') {
            return Ok(Self::Path(arg.into()));
        }
        Name::new(arg)
            .map(Self::Name)
            .map_err(|e| LookupError::BadName {
                given: arg.into(),
                reason: e.to_string(),
            })
    }
}

/// An environment file that was found and read.
#[derive(Debug, Clone)]
pub struct EnvFile {
    /// The file's resolved path.
    pub path: PathBuf,
    pub text: String,
    /// The name asked for, when the file was looked up by name.
    pub asked: Option<Name>,
}

/// The rule for a file found by name: owned by `uid`, not writable by group
/// or others.
fn check_file_owner_and_mode(path: &Path, uid: u32) -> Result<(), LookupError> {
    let meta = std::fs::symlink_metadata(path).map_err(|source| LookupError::Io {
        path: path.into(),
        source,
    })?;
    if meta.uid() != uid {
        return Err(LookupError::WrongOwner {
            path: path.into(),
            owner: meta.uid(),
            uid,
        });
    }
    let mode = meta.mode() & 0o7777;
    if mode & 0o022 != 0 {
        return Err(LookupError::Writable {
            path: path.into(),
            mode,
        });
    }
    Ok(())
}

impl EnvFile {
    /// Look the file up and read it. `config_dir` is only used for names.
    /// The file must be a regular file, not reached through a symbolic
    /// link, and at most [`MAX_INPUT_BYTES`] long.
    pub fn load(target: &Target, config_dir: &Path, uid: u32) -> Result<Self, LookupError> {
        let (wanted, asked) = match target {
            Target::Path(p) => (p.clone(), None),
            Target::Name(n) => (
                config_dir
                    .join("environments")
                    .join(format!("{}.toml", n.as_str())),
                Some(n.clone()),
            ),
        };
        if asked.is_some() {
            // Found by name: whoever can write in this folder can rewrite
            // the environment's limits.
            check_folder(&config_dir.join("environments"), "environments folder", uid)?;
        }
        let io = |source| LookupError::Io {
            path: wanted.clone(),
            source,
        };
        let wanted = std::path::absolute(&wanted).map_err(io)?;
        let io = |source| LookupError::Io {
            path: wanted.clone(),
            source,
        };
        let before = match std::fs::symlink_metadata(&wanted) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(LookupError::Missing { path: wanted });
            }
            Err(e) => return Err(io(e)),
        };
        if before.file_type().is_symlink() {
            return Err(LookupError::Symlink { path: wanted });
        }
        if !before.is_file() {
            return Err(LookupError::NotRegular { path: wanted });
        }
        if asked.is_some() {
            check_file_owner_and_mode(&wanted, uid)?;
        }
        let too_large = || LookupError::TooLarge {
            path: wanted.clone(),
            max: MAX_INPUT_BYTES,
        };
        if before.len() > MAX_INPUT_BYTES as u64 {
            return Err(too_large());
        }
        let file = std::fs::File::open(&wanted).map_err(io)?;
        // What was opened must be what was checked, not something swapped in
        // between.
        let opened = file.metadata().map_err(io)?;
        if !opened.is_file() || (opened.dev(), opened.ino()) != (before.dev(), before.ino()) {
            return Err(LookupError::NotRegular { path: wanted });
        }
        let mut bytes = Vec::new();
        file.take(MAX_INPUT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(io)?;
        if bytes.len() > MAX_INPUT_BYTES {
            return Err(too_large());
        }
        let text = String::from_utf8(bytes).map_err(|_| LookupError::NotUtf8 {
            path: wanted.clone(),
        })?;
        let path = std::fs::canonicalize(&wanted).map_err(io)?;
        Ok(Self { path, text, asked })
    }

    /// When looked up by name, the file's `name` must be that name. A file
    /// given by path has no name to match.
    pub fn check_name(&self, actual: &Name) -> Result<(), LookupError> {
        match &self.asked {
            Some(asked) if asked != actual => Err(LookupError::NameMismatch {
                asked: asked.as_str().into(),
                actual: actual.as_str().into(),
            }),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn me() -> u32 {
        rustix::process::getuid().as_raw()
    }

    fn mode(p: &Path, m: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    }

    fn name(s: &str) -> Name {
        Name::new(s).unwrap()
    }

    /// A config folder with `environments/<file>` holding `text`.
    fn config_with(file: &str, text: &str) -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("environments");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join(file), text).unwrap();
        t
    }

    #[test]
    fn classifies_paths_and_names() {
        assert_eq!(
            Target::classify("proj").unwrap(),
            Target::Name(name("proj"))
        );
        assert_eq!(
            Target::classify("proj.toml").unwrap(),
            Target::Path("proj.toml".into())
        );
        assert_eq!(
            Target::classify("./proj").unwrap(),
            Target::Path("./proj".into())
        );
        assert_eq!(
            Target::classify("/a/b").unwrap(),
            Target::Path("/a/b".into())
        );
    }

    #[test]
    fn a_bad_name_is_refused() {
        for bad in ["Proj", "a_b", "-x", "a--b", ""] {
            let e = Target::classify(bad).unwrap_err();
            assert!(matches!(e, LookupError::BadName { .. }), "{bad}: {e}");
        }
    }

    #[test]
    fn a_dotdot_name_is_a_path_and_so_never_a_lookup_in_the_config_folder() {
        assert_eq!(
            Target::classify("../x").unwrap(),
            Target::Path("../x".into())
        );
    }

    #[test]
    fn loads_by_name() {
        let t = config_with("proj.toml", "name = \"proj\"\n");
        let f = EnvFile::load(&Target::Name(name("proj")), t.path(), me()).unwrap();
        assert_eq!(f.text, "name = \"proj\"\n");
        assert_eq!(f.asked, Some(name("proj")));
        assert_eq!(
            f.path,
            t.path()
                .canonicalize()
                .unwrap()
                .join("environments/proj.toml")
        );
    }

    #[test]
    fn loads_by_path_without_a_name_check() {
        let t = config_with("other.toml", "name = \"proj\"\n");
        let p = t.path().join("environments/other.toml");
        let f = EnvFile::load(&Target::Path(p.clone()), Path::new("/nonexistent"), me()).unwrap();
        assert_eq!(f.asked, None);
        assert_eq!(f.path, p.canonicalize().unwrap());
        f.check_name(&name("proj")).unwrap();
        f.check_name(&name("anything")).unwrap();
    }

    #[test]
    fn a_missing_file_is_refused_and_named() {
        let t = tempfile::tempdir().unwrap();
        let e = EnvFile::load(&Target::Name(name("proj")), t.path(), me()).unwrap_err();
        assert!(matches!(e, LookupError::Missing { .. }), "{e}");
        assert!(
            e.to_string().contains(
                &t.path()
                    .join("environments/proj.toml")
                    .display()
                    .to_string()
            ),
            "{e}"
        );
        let p = t.path().join("x.toml");
        let e = EnvFile::load(&Target::Path(p), t.path(), me()).unwrap_err();
        assert!(matches!(e, LookupError::Missing { .. }), "{e}");
    }

    #[test]
    fn a_symlinked_file_is_refused() {
        let t = config_with("real.toml", "name = \"proj\"\n");
        let dir = t.path().join("environments");
        symlink(dir.join("real.toml"), dir.join("proj.toml")).unwrap();
        let e = EnvFile::load(&Target::Name(name("proj")), t.path(), me()).unwrap_err();
        assert!(matches!(e, LookupError::Symlink { .. }), "{e}");
        let e = EnvFile::load(&Target::Path(dir.join("proj.toml")), t.path(), me()).unwrap_err();
        assert!(matches!(e, LookupError::Symlink { .. }), "{e}");
    }

    #[test]
    fn a_directory_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("d.toml");
        std::fs::create_dir(&dir).unwrap();
        let e = EnvFile::load(&Target::Path(dir), t.path(), me()).unwrap_err();
        assert!(matches!(e, LookupError::NotRegular { .. }), "{e}");
    }

    #[test]
    fn a_name_mismatch_is_refused_when_looked_up_by_name() {
        let t = config_with("proj.toml", "name = \"other\"\n");
        let f = EnvFile::load(&Target::Name(name("proj")), t.path(), me()).unwrap();
        let e = f.check_name(&name("other")).unwrap_err();
        assert!(matches!(e, LookupError::NameMismatch { .. }), "{e}");
        assert!(e.to_string().contains("proj") && e.to_string().contains("other"));
        f.check_name(&name("proj")).unwrap();
    }

    #[test]
    fn an_oversized_file_is_refused() {
        let big = "#".repeat(envctl_config::MAX_INPUT_BYTES + 1);
        let t = config_with("proj.toml", &big);
        let e = EnvFile::load(&Target::Name(name("proj")), t.path(), me()).unwrap_err();
        assert!(matches!(e, LookupError::TooLarge { .. }), "{e}");
    }

    #[test]
    fn a_file_of_exactly_the_cap_is_read() {
        let text = "#".repeat(envctl_config::MAX_INPUT_BYTES);
        let t = config_with("proj.toml", &text);
        let f = EnvFile::load(&Target::Name(name("proj")), t.path(), me()).unwrap();
        assert_eq!(f.text.len(), envctl_config::MAX_INPUT_BYTES);
    }

    #[test]
    fn a_file_that_is_not_utf8_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("x.toml");
        std::fs::write(&p, [0xff, 0xfe]).unwrap();
        let e = EnvFile::load(&Target::Path(p), t.path(), me()).unwrap_err();
        assert!(matches!(e, LookupError::NotUtf8 { .. }), "{e}");
    }

    #[test]
    fn an_environments_folder_others_can_write_is_refused() {
        let t = config_with("proj.toml", "name = \"proj\"\n");
        mode(&t.path().join("environments"), 0o770);
        let e = EnvFile::load(&Target::Name(name("proj")), t.path(), me()).unwrap_err();
        assert!(matches!(e, LookupError::Folder(_)), "{e}");
    }

    #[test]
    fn a_file_found_by_name_must_not_be_writable_by_group_or_others() {
        let t = config_with("proj.toml", "name = \"proj\"\n");
        let f = t.path().join("environments/proj.toml");
        for m in [0o664, 0o646, 0o666] {
            mode(&f, m);
            let e = EnvFile::load(&Target::Name(name("proj")), t.path(), me()).unwrap_err();
            assert!(matches!(e, LookupError::Writable { .. }), "{m:o}: {e}");
        }
        mode(&f, 0o600);
        EnvFile::load(&Target::Name(name("proj")), t.path(), me()).unwrap();
    }

    #[test]
    fn a_file_found_by_name_with_another_owner_is_refused() {
        let t = config_with("proj.toml", "name = \"proj\"\n");
        let e =
            EnvFile::load(&Target::Name(name("proj")), t.path(), me().wrapping_add(1)).unwrap_err();
        // The environments folder is checked first and has the same owner.
        assert!(
            matches!(e, LookupError::Folder(_) | LookupError::WrongOwner { .. }),
            "{e}"
        );
    }

    #[test]
    fn a_file_with_another_owner_is_refused_even_when_the_folders_pass() {
        let t = config_with("proj.toml", "name = \"proj\"\n");
        let env = t.path().join("environments");
        // Check the file rule alone.
        let e =
            check_file_owner_and_mode(&env.join("proj.toml"), me().wrapping_add(1)).unwrap_err();
        assert!(matches!(e, LookupError::WrongOwner { .. }), "{e}");
    }

    #[test]
    fn a_group_writable_file_given_by_path_is_accepted() {
        let t = config_with("proj.toml", "name = \"proj\"\n");
        let f = t.path().join("environments/proj.toml");
        mode(&f, 0o664);
        EnvFile::load(&Target::Path(f), t.path(), me()).unwrap();
    }
}

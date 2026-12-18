//! envctl's folders and the checks on them. See "Where envctl keeps its
//! files" in `docs/cli.md`. Nothing here reads the process environment: the
//! caller passes the values in.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The environment variables folder resolution depends on.
#[derive(Debug, Clone, Default)]
pub struct EnvVars {
    pub home: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub xdg_state_home: Option<PathBuf>,
    pub xdg_runtime_dir: Option<PathBuf>,
}

/// Where envctl keeps its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    pub home: PathBuf,
    pub config: PathBuf,
    pub state: PathBuf,
    pub control_socket: PathBuf,
    /// `XDG_RUNTIME_DIR`, when set to an absolute path.
    pub runtime_dir: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DirsError {
    #[error(
        "HOME is not set; refused, because envctl's folders and `~` paths cannot be placed without it"
    )]
    HomeUnset,
    #[error("HOME is `{0}`, which is not an absolute path; refused, because it must be absolute")]
    HomeNotAbsolute(String),
}

/// An `XDG_*` value, if it is an absolute path; otherwise it is ignored, as
/// the XDG specification says.
fn absolute(value: &Option<PathBuf>) -> Option<&Path> {
    value.as_deref().filter(|p| p.is_absolute())
}

impl Dirs {
    /// Place envctl's folders from the environment values passed in.
    pub fn resolve(vars: &EnvVars) -> Result<Self, DirsError> {
        let home = match vars.home.as_deref() {
            None => return Err(DirsError::HomeUnset),
            Some(h) if !h.is_absolute() => {
                return Err(DirsError::HomeNotAbsolute(h.display().to_string()));
            }
            Some(h) => h.to_path_buf(),
        };
        let config = absolute(&vars.xdg_config_home)
            .map_or_else(|| home.join(".config"), Path::to_path_buf)
            .join("envctl");
        let state = absolute(&vars.xdg_state_home)
            .map_or_else(|| home.join(".local/state"), Path::to_path_buf)
            .join("envctl");
        let runtime_dir = absolute(&vars.xdg_runtime_dir).map(Path::to_path_buf);
        let control_socket = match &runtime_dir {
            Some(r) => r.join("envctl/control.sock"),
            None => state.join("control.sock"),
        };
        Ok(Self {
            home,
            config,
            state,
            control_socket,
            runtime_dir,
        })
    }
}

/// Why a folder was refused. `label` names it ("configuration folder").
#[derive(Debug, thiserror::Error)]
pub enum FolderError {
    #[error(
        "the {label} `{}` is owned by user {owner}, not by you (user {uid}); refused, because its owner can rewrite an environment's limits",
        path.display()
    )]
    WrongOwner {
        label: String,
        path: PathBuf,
        owner: u32,
        uid: u32,
    },
    #[error(
        "the {label} `{}` has mode {mode:04o}, which lets group or others write to it; refused, because whoever can write there can rewrite an environment's limits (fix: chmod go-w)",
        path.display()
    )]
    Writable {
        label: String,
        path: PathBuf,
        mode: u32,
    },
    #[error(
        "the {label} `{}` is a symbolic link; refused, because envctl's folders must be real folders",
        path.display()
    )]
    Symlink { label: String, path: PathBuf },
    #[error(
        "the {label} `{}` is not a directory; refused",
        path.display()
    )]
    NotADirectory { label: String, path: PathBuf },
    #[error("cannot inspect the {label} `{}`: {source}", path.display())]
    Io {
        label: String,
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Refuse a folder that someone else could have changed: owned by another
/// user than `uid`, writable by group or others, a symlink, or not a
/// directory. A missing folder is accepted: envctl creates it (mode 0700)
/// only when a command needs to write.
pub fn check_folder(path: &Path, label: &str, uid: u32) -> Result<(), FolderError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(FolderError::Io {
                label: label.into(),
                path: path.into(),
                source,
            });
        }
    };
    let (label, path) = (label.to_owned(), path.to_path_buf());
    if meta.file_type().is_symlink() {
        return Err(FolderError::Symlink { label, path });
    }
    if !meta.is_dir() {
        return Err(FolderError::NotADirectory { label, path });
    }
    if meta.uid() != uid {
        return Err(FolderError::WrongOwner {
            label,
            path,
            owner: meta.uid(),
            uid,
        });
    }
    let mode = meta.mode() & 0o7777;
    if mode & 0o022 != 0 {
        return Err(FolderError::Writable { label, path, mode });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn vars(home: &str) -> EnvVars {
        EnvVars {
            home: Some(home.into()),
            ..EnvVars::default()
        }
    }

    #[test]
    fn defaults_come_from_home() {
        let d = Dirs::resolve(&vars("/home/a")).unwrap();
        assert_eq!(d.home, Path::new("/home/a"));
        assert_eq!(d.config, Path::new("/home/a/.config/envctl"));
        assert_eq!(d.state, Path::new("/home/a/.local/state/envctl"));
        assert_eq!(
            d.control_socket,
            Path::new("/home/a/.local/state/envctl/control.sock")
        );
        assert_eq!(d.runtime_dir, None);
    }

    #[test]
    fn xdg_values_override_the_defaults() {
        let mut v = vars("/home/a");
        v.xdg_config_home = Some("/cfg".into());
        v.xdg_state_home = Some("/st".into());
        v.xdg_runtime_dir = Some("/run/user/1".into());
        let d = Dirs::resolve(&v).unwrap();
        assert_eq!(d.config, Path::new("/cfg/envctl"));
        assert_eq!(d.state, Path::new("/st/envctl"));
        assert_eq!(
            d.control_socket,
            Path::new("/run/user/1/envctl/control.sock")
        );
        assert_eq!(d.runtime_dir.as_deref(), Some(Path::new("/run/user/1")));
    }

    #[test]
    fn relative_xdg_values_are_ignored() {
        let mut v = vars("/home/a");
        v.xdg_config_home = Some("cfg".into());
        v.xdg_state_home = Some("".into());
        v.xdg_runtime_dir = Some("run".into());
        let d = Dirs::resolve(&v).unwrap();
        assert_eq!(d.config, Path::new("/home/a/.config/envctl"));
        assert_eq!(d.state, Path::new("/home/a/.local/state/envctl"));
        assert_eq!(
            d.control_socket,
            Path::new("/home/a/.local/state/envctl/control.sock")
        );
        assert_eq!(d.runtime_dir, None);
    }

    #[test]
    fn home_must_be_set_and_absolute() {
        assert!(matches!(
            Dirs::resolve(&EnvVars::default()),
            Err(DirsError::HomeUnset)
        ));
        assert!(matches!(
            Dirs::resolve(&vars("home/a")),
            Err(DirsError::HomeNotAbsolute(_))
        ));
        assert!(matches!(
            Dirs::resolve(&vars("")),
            Err(DirsError::HomeNotAbsolute(_))
        ));
    }

    fn folder_with_mode(mode: u32) -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        std::fs::set_permissions(t.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        t
    }

    fn me(p: &Path) -> u32 {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(p).unwrap().uid()
    }

    #[test]
    fn a_private_folder_is_accepted() {
        let t = folder_with_mode(0o700);
        check_folder(t.path(), "configuration folder", me(t.path())).unwrap();
    }

    #[test]
    fn a_folder_writable_by_group_or_others_is_refused() {
        for mode in [0o770, 0o757, 0o720, 0o702] {
            let t = folder_with_mode(mode);
            let e = check_folder(t.path(), "configuration folder", me(t.path())).unwrap_err();
            assert!(matches!(e, FolderError::Writable { .. }), "{mode:o}: {e}");
            assert!(e.to_string().contains("configuration folder"));
        }
    }

    #[test]
    fn a_folder_only_readable_by_others_is_accepted() {
        let t = folder_with_mode(0o755);
        check_folder(t.path(), "state folder", me(t.path())).unwrap();
    }

    #[test]
    fn a_folder_owned_by_someone_else_is_refused() {
        let t = folder_with_mode(0o700);
        let other = me(t.path()).wrapping_add(1);
        let e = check_folder(t.path(), "state folder", other).unwrap_err();
        assert!(matches!(e, FolderError::WrongOwner { .. }), "{e}");
    }

    #[test]
    fn a_symlinked_folder_is_refused() {
        let t = folder_with_mode(0o700);
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = t.path().join("link");
        symlink(&real, &link).unwrap();
        let e = check_folder(&link, "state folder", me(&real)).unwrap_err();
        assert!(matches!(e, FolderError::Symlink { .. }), "{e}");
    }

    #[test]
    fn a_file_is_refused() {
        let t = folder_with_mode(0o700);
        let f = t.path().join("f");
        std::fs::write(&f, b"x").unwrap();
        let e = check_folder(&f, "state folder", me(&f)).unwrap_err();
        assert!(matches!(e, FolderError::NotADirectory { .. }), "{e}");
    }

    #[test]
    fn a_missing_folder_is_accepted() {
        let t = folder_with_mode(0o700);
        check_folder(&t.path().join("nope"), "state folder", me(t.path())).unwrap();
    }
}

//! Validation, the second stage: what an environment file would do on this
//! machine. See `docs/validation.md`.
//!
//! This part covers host paths: `~` expansion, resolution, kind and text of
//! bind mounts (`rw`, `ro`). Other modes pass through unchecked for now.
//!
//! Validation errors reuse [`ConfigError`]. They have no line and column,
//! because there is no TOML position here: `position()` is `None`, and the
//! `path()` (`mounts[2].host`) says where the problem is.

use crate::error::{ConfigError, ConfigErrors};
use crate::hostfs::{FileKind, HostFs};
use crate::model::{Environment, HostPath, Mount};
use crate::tiers::{self, MountInfo};
use std::io;
use std::path::{Path, PathBuf};

/// What validation reads besides the file and the filesystem. Everything
/// the checks depend on is passed in; nothing is read from the process
/// environment here.
///
/// What a real caller always knows is required by [`Inputs::new`], so
/// forgetting one is a compile error and not a silent loss of protection.
/// What it may not know is optional: the home folder (`HOME` can be unset,
/// and then every bind mount is refused), the engine socket and
/// `XDG_RUNTIME_DIR`.
#[derive(Debug, Clone)]
pub struct Inputs {
    pub(crate) platform: Platform,
    pub(crate) config_dir: PathBuf,
    pub(crate) state_dir: PathBuf,
    pub(crate) control_socket: PathBuf,
    pub(crate) env_file: PathBuf,
    pub(crate) home: Option<PathBuf>,
    pub(crate) engine_socket: Option<PathBuf>,
    pub(crate) xdg_runtime_dir: Option<PathBuf>,
}

/// Which set of platform rules applies. A plain input, so tests can run
/// either set on either machine; the caller picks it from the host. There
/// is no default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    MacOs,
}

impl Inputs {
    /// The required inputs: the platform, envctl's configuration folder,
    /// its state folder (keys, known hosts, logs, approvals), its control
    /// socket, and the path of the environment file being validated.
    pub fn new(
        platform: Platform,
        config_dir: impl Into<PathBuf>,
        state_dir: impl Into<PathBuf>,
        control_socket: impl Into<PathBuf>,
        env_file: impl Into<PathBuf>,
    ) -> Self {
        Self {
            platform,
            config_dir: config_dir.into(),
            state_dir: state_dir.into(),
            control_socket: control_socket.into(),
            env_file: env_file.into(),
            home: None,
            engine_socket: None,
            xdg_runtime_dir: None,
        }
    }

    /// The home folder, normally the value of `HOME`, read by the caller.
    /// An empty or relative value is kept and makes `~` paths be refused.
    /// Without a usable home folder every bind mount is refused.
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    /// The home folder, if it is usable: set, not empty and absolute.
    pub fn home(&self) -> Option<&Path> {
        self.home
            .as_deref()
            .filter(|h| !h.as_os_str().is_empty() && h.is_absolute())
    }

    /// The configured engine's socket, as the engine reports it. Without
    /// it validation warns that the socket could not be checked; the engine
    /// folders are checked regardless.
    pub fn with_engine_socket(mut self, path: impl Into<PathBuf>) -> Self {
        self.engine_socket = Some(path.into());
        self
    }

    /// `XDG_RUNTIME_DIR`, read by the caller.
    pub fn with_xdg_runtime_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.xdg_runtime_dir = Some(path.into());
        self
    }
}

/// Whether a bind mount's host path is a folder or a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    Directory,
    File,
}

/// What validation found for one mount.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MountCheck {
    /// A bind mount (`rw`, `ro`): the path that will really be mounted.
    Bind {
        resolved: PathBuf,
        kind: HostKind,
        /// Credential locations the mount covers (only with `sensitive`).
        credentials: Vec<PathBuf>,
    },
    /// Not checked yet: volume, hidden and redacted mounts.
    Unchecked,
}

/// A parsed mount plus what validation found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedMount {
    pub mount: Mount,
    pub check: MountCheck,
}

/// Something allowed that is probably not what was meant. Never stops
/// `apply`. No check produces one yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// Where, such as `mounts[1]`.
    pub path: String,
    pub message: String,
}

/// The result of a successful validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validated {
    /// One entry per mount, in file order.
    pub mounts: Vec<ValidatedMount>,
    pub warnings: Vec<Warning>,
}

/// Validate `env` against the host, reporting every problem found.
/// Reads the host through `fs` and never changes it.
pub fn validate(
    env: &Environment,
    inputs: &Inputs,
    fs: &dyn HostFs,
) -> Result<Validated, ConfigErrors> {
    let mut errors = Vec::new();
    let mut mounts = Vec::new();
    let mut warnings = Vec::new();
    for (i, mount) in env.mounts.iter().enumerate() {
        let check = match mount {
            Mount::Bind {
                host,
                at,
                access,
                sensitive,
            } => match check_bind_host(host, inputs, fs).and_then(|check| {
                let info = MountInfo {
                    written: host.as_str(),
                    at: at.as_str(),
                    access: *access,
                    sensitive: *sensitive,
                };
                with_tiers(fs, inputs, check, &info)
            }) {
                Ok(check) => {
                    if let MountCheck::Bind { credentials, .. } = &check
                        && *sensitive
                        && credentials.is_empty()
                    {
                        warnings.push(Warning {
                            path: format!("mounts[{i}].sensitive"),
                            message: format!(
                                "`sensitive = true` but `{}` covers no credential location; remove it, so the flag does not outlive its reason",
                                host.as_str()
                            ),
                        });
                    }
                    check
                }
                Err(message) => {
                    errors.push(ConfigError::new(format!("mounts[{i}].host"), None, message));
                    continue;
                }
            },
            _ => MountCheck::Unchecked,
        };
        mounts.push(ValidatedMount {
            mount: mount.clone(),
            check,
        });
    }
    if inputs.engine_socket.is_none() && env.mounts.iter().any(|m| matches!(m, Mount::Bind { .. }))
    {
        warnings.push(Warning {
            path: "inputs.engine_socket".into(),
            message: "the engine's socket path is not known, so the engine's own socket could not be checked against bind mounts; the engine folders are still checked".into(),
        });
    }
    match ConfigErrors::from_vec(errors) {
        Some(errors) => Err(errors),
        None => Ok(Validated { mounts, warnings }),
    }
}

/// Host path steps 1 to 4 of the spec. The error is the message.
fn check_bind_host(
    host: &HostPath,
    inputs: &Inputs,
    fs: &dyn HostFs,
) -> Result<MountCheck, String> {
    let written = host.as_str();
    let expanded = expand_tilde(written, inputs.home.as_deref())?;

    let resolved = fs.resolve(&expanded).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            format!(
                "`{written}` ({}) does not exist; envctl does not create host paths for bind mounts",
                shown(&expanded)
            )
        } else {
            format!(
                "`{written}` ({}) cannot be resolved: {e}",
                shown(&expanded)
            )
        }
    })?;
    let from = if expanded.as_os_str() == written {
        String::new()
    } else {
        format!(" ({})", shown(&expanded))
    };
    let at = |what: &str| {
        format!(
            "`{written}`{from} resolves to `{}`, {what}",
            shown(&resolved)
        )
    };

    let meta = fs
        .metadata(&resolved)
        .map_err(|e| at(&format!("which cannot be read: {e}")))?;
    let kind = match meta.kind {
        FileKind::Directory => HostKind::Directory,
        FileKind::File => HostKind::File,
        other => {
            return Err(at(&format!(
                "which is {}; only folders and regular files can be mounted",
                kind_name(other)
            )));
        }
    };

    check_text(&resolved).map_err(|why| {
        at(&format!(
            "{why}. The path is passed to the engine's mount option, so it must be plain text; \
             make a symbolic link with a plain name and use that"
        ))
    })?;

    Ok(MountCheck::Bind {
        resolved,
        kind,
        credentials: Vec::new(),
    })
}

fn kind_name(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Directory => "a directory",
        FileKind::File => "a regular file",
        FileKind::Symlink => "a symbolic link",
        FileKind::Socket => "a socket (a door to whatever serves it)",
        FileKind::Other => "a device, pipe or other special file",
    }
}

fn expand_tilde(written: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    let rest = if written == "~" {
        ""
    } else if let Some(rest) = written.strip_prefix("~/") {
        rest
    } else {
        return Ok(PathBuf::from(written));
    };
    let refuse = |why: String| {
        Err(format!(
            "`{written}` uses `~`, but {why}; use an absolute path"
        ))
    };
    let Some(home) = home else {
        return refuse("the home folder is not known (HOME is not set)".into());
    };
    if home.as_os_str().is_empty() {
        return refuse("the home folder is empty (HOME is set to an empty value)".into());
    }
    if !home.is_absolute() {
        return refuse(format!(
            "the home folder `{}` is not absolute (HOME must start with `/`)",
            shown(home)
        ));
    }
    Ok(if rest.is_empty() {
        home.to_path_buf()
    } else {
        home.join(rest)
    })
}

/// Valid UTF-8, no `,` and no control characters. The error is a reason.
fn check_text(path: &Path) -> Result<(), String> {
    let Some(text) = path.to_str() else {
        return Err(format!("which is not valid UTF-8 (`{}`)", shown(path)));
    };
    for c in text.chars() {
        if c == ',' {
            return Err("which contains a comma (`,`)".into());
        }
        if c.is_control() {
            return Err(format!(
                "which contains the control character `{}`",
                c.escape_default()
            ));
        }
    }
    Ok(())
}

/// A path for an error message: control characters escaped, so a hostile
/// name cannot rewrite the terminal.
pub(crate) fn shown(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

fn with_tiers(
    fs: &dyn HostFs,
    inputs: &Inputs,
    check: MountCheck,
    info: &MountInfo<'_>,
) -> Result<MountCheck, String> {
    match check {
        MountCheck::Bind { resolved, kind, .. } => {
            let credentials = tiers::check(fs, inputs, &resolved, info)?;
            Ok(MountCheck::Bind {
                resolved,
                kind,
                credentials,
            })
        }
        other => Ok(other),
    }
}

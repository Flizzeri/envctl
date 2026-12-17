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
use crate::nesting::{self, Extra};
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
    /// Inputs that are set but not absolute, by name.
    pub(crate) fn not_absolute(&self) -> Vec<(&'static str, &Path)> {
        let all = [
            ("config_dir", Some(&self.config_dir)),
            ("state_dir", Some(&self.state_dir)),
            ("control_socket", Some(&self.control_socket)),
            ("env_file", Some(&self.env_file)),
            ("engine_socket", self.engine_socket.as_ref()),
            ("xdg_runtime_dir", self.xdg_runtime_dir.as_ref()),
        ];
        all.into_iter()
            .filter_map(|(n, p)| p.map(|p| (n, p.as_path())))
            .filter(|(_, p)| !p.is_absolute())
            .collect()
    }

    pub fn with_xdg_runtime_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.xdg_runtime_dir = Some(path.into());
        self
    }
}

/// Whether a bind mount's host path, or a covered path, is a folder or a
/// file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    Directory,
    File,
}

/// Something `apply` will create on the host: a mount point in the
/// enclosing bind mount's folder. Validation creates nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToCreate {
    pub path: PathBuf,
    pub kind: HostKind,
}

/// What validation found for one mount.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MountCheck {
    /// A bind mount (`rw`, `ro`).
    Bind {
        /// The path that will really be mounted.
        resolved: PathBuf,
        kind: HostKind,
        /// Credential locations the mount covers (only with `sensitive`).
        credentials: Vec<PathBuf>,
        /// Mount point to create in the enclosing bind mount's folder,
        /// missing parents first. Empty when there is nothing to create.
        to_create: Vec<ToCreate>,
    },
    /// A volume. `to_create` as for `Bind`.
    Volume { to_create: Vec<ToCreate> },
    /// A `hidden` or `redacted` mount: the host path it covers.
    Covered {
        host: PathBuf,
        /// Index of the enclosing bind mount that brings the path in.
        enclosing: usize,
        kind: HostKind,
    },
}

/// A parsed mount plus what validation found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedMount {
    pub mount: Mount,
    pub check: MountCheck,
}

/// Something allowed that is probably not what was meant. Never stops
/// `apply`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// Where, such as `mounts[1].mode`.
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

/// A bind mount whose host path passed steps 1 to 4 and the tiers.
#[derive(Debug, Clone)]
pub(crate) struct Bound {
    pub resolved: PathBuf,
    pub kind: HostKind,
    pub credentials: Vec<PathBuf>,
}

/// Validate `env` against the host, reporting every problem found.
/// Reads the host through `fs` and never changes it.
pub fn validate(
    env: &Environment,
    inputs: &Inputs,
    fs: &dyn HostFs,
) -> Result<Validated, ConfigErrors> {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    let bad_inputs = inputs.not_absolute();
    for (name, path) in &bad_inputs {
        errors.push(ConfigError::new(
            format!("inputs.{name}"),
            None,
            format!(
                "`{}` is not an absolute path; refused, because nothing can be checked against a relative path",
                shown(path)
            ),
        ));
    }

    // Host paths, tiers.
    let mut bound: Vec<Option<Bound>> = vec![None; env.mounts.len()];
    for (i, mount) in env.mounts.iter().enumerate() {
        let Mount::Bind {
            host,
            at,
            access,
            sensitive,
        } = mount
        else {
            continue;
        };
        let result = if let Some((name, _)) = bad_inputs.first() {
            Err(format!(
                "`{}` is refused: the input `{name}` is not an absolute path, so the protected locations cannot be checked",
                host.as_str()
            ))
        } else {
            check_bind_host(host, inputs, fs).and_then(|b| {
                let info = MountInfo {
                    written: host.as_str(),
                    at: at.as_str(),
                    access: *access,
                    sensitive: *sensitive,
                };
                with_tiers(fs, inputs, b, &info)
            })
        };
        match result {
            Ok(b) => {
                if *sensitive && b.credentials.is_empty() {
                    warnings.push(Warning {
                        path: format!("mounts[{i}].sensitive"),
                        message: format!(
                            "`sensitive = true` but `{}` covers no credential location; remove it, so the flag does not outlive its reason",
                            host.as_str()
                        ),
                    });
                }
                bound[i] = Some(b);
            }
            Err(message) => {
                errors.push(ConfigError::new(format!("mounts[{i}].host"), None, message));
            }
        }
    }
    if inputs.engine_socket.is_none() && env.mounts.iter().any(|m| matches!(m, Mount::Bind { .. }))
    {
        warnings.push(Warning {
            path: "inputs.engine_socket".into(),
            message: "the engine's socket path is not known, so the engine's own socket could not be checked against bind mounts; the engine folders are still checked".into(),
        });
    }

    // Container paths, nesting, hidden and redacted, mount points.
    let extras = nesting::check(fs, &env.mounts, &bound, &mut errors, &mut warnings);

    if let Some(errors) = ConfigErrors::from_vec(errors) {
        return Err(errors);
    }
    let mut mounts = Vec::new();
    for (i, mount) in env.mounts.iter().enumerate() {
        let check = match (mount, &bound[i], &extras[i]) {
            (Mount::Bind { .. }, Some(b), Extra::ToCreate(to_create)) => MountCheck::Bind {
                resolved: b.resolved.clone(),
                kind: b.kind,
                credentials: b.credentials.clone(),
                to_create: to_create.clone(),
            },
            (Mount::Volume { .. }, _, Extra::ToCreate(to_create)) => MountCheck::Volume {
                to_create: to_create.clone(),
            },
            (
                Mount::Hidden { .. } | Mount::Redacted { .. },
                _,
                Extra::Covered {
                    host,
                    enclosing,
                    kind,
                },
            ) => MountCheck::Covered {
                host: host.clone(),
                enclosing: *enclosing,
                kind: *kind,
            },
            _ => continue,
        };
        mounts.push(ValidatedMount {
            mount: mount.clone(),
            check,
        });
    }
    Ok(Validated { mounts, warnings })
}

/// Host path steps 1 to 4 of the spec. The error is the message.
fn check_bind_host(host: &HostPath, inputs: &Inputs, fs: &dyn HostFs) -> Result<Bound, String> {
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

    Ok(Bound {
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
    mut bound: Bound,
    info: &MountInfo<'_>,
) -> Result<Bound, String> {
    bound.credentials = tiers::check(fs, inputs, &bound.resolved, info)?;
    Ok(bound)
}

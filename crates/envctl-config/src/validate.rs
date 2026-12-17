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
use std::io;
use std::path::{Path, PathBuf};

/// What validation reads besides the file and the filesystem. Everything
/// the checks depend on is passed in; nothing is read from the process
/// environment here. Build it with [`Inputs::new`] and the `with_*` methods.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    home: Option<PathBuf>,
}

impl Inputs {
    /// No inputs set: `~` paths will be refused.
    pub fn new() -> Self {
        Self::default()
    }

    /// The home folder, normally the value of `HOME`, read by the caller.
    /// An empty or relative value is kept and makes `~` paths be refused.
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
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
    Bind { resolved: PathBuf, kind: HostKind },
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
    for (i, mount) in env.mounts.iter().enumerate() {
        let check = match mount {
            Mount::Bind { host, .. } => match check_bind_host(host, inputs, fs) {
                Ok(check) => check,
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
    match ConfigErrors::from_vec(errors) {
        Some(errors) => Err(errors),
        None => Ok(Validated {
            mounts,
            warnings: Vec::new(),
        }),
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

    Ok(MountCheck::Bind { resolved, kind })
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
fn shown(path: &Path) -> String {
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

//! What `validate` reports, as data (the `--json` document) and as text.
//! The JSON types are defined here, not in `envctl-config`, which has no
//! serde output of its own.

use envctl_config::{
    Access, ConfigError, HostKind, Mount, MountCheck, ToCreate, Validated, ValidatedMount, Warning,
};
use serde::Serialize;
use std::io::{self, Write};
use std::path::Path;

/// The version of the JSON documents. Bumped when a field changes meaning.
pub const SCHEMA: u32 = 1;

#[derive(Debug, Serialize)]
pub struct Report {
    pub schema: u32,
    pub ok: bool,
    pub errors: Vec<ErrorItem>,
    pub warnings: Vec<WarningItem>,
    pub mounts: Vec<MountItem>,
}

#[derive(Debug, Serialize)]
pub struct ErrorItem {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WarningItem {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct ToCreateItem {
    pub path: String,
    pub kind: &'static str,
}

/// One mount. Which fields are present depends on `mode`:
/// - `rw`, `ro` (bind): `host` as written, `resolved`, `kind`,
///   `credentials`, `to_create`;
/// - `volume`: `to_create`;
/// - `hidden`, `redacted`: `resolved` (the host path covered), `kind`,
///   `enclosing` (index of the bind mount that brings it in), and `show`
///   for `redacted`.
#[derive(Debug, Serialize)]
pub struct MountItem {
    pub mode: &'static str,
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credentials: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_create: Option<Vec<ToCreateItem>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enclosing: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show: Option<Vec<String>>,
}

fn shown(p: &Path) -> String {
    p.display().to_string()
}

fn kind(k: HostKind) -> &'static str {
    match k {
        HostKind::Directory => "directory",
        HostKind::File => "file",
    }
}

fn to_create(items: &[ToCreate]) -> Vec<ToCreateItem> {
    items
        .iter()
        .map(|t| ToCreateItem {
            path: shown(&t.path),
            kind: kind(t.kind),
        })
        .collect()
}

impl ErrorItem {
    /// A refusal that is not about a line of the file, such as an unusable
    /// folder. `path` says what was refused.
    pub fn refused(path: &str, message: impl std::fmt::Display) -> Self {
        Self {
            path: path.into(),
            line: None,
            column: None,
            message: message.to_string(),
        }
    }
}

impl From<&ConfigError> for ErrorItem {
    fn from(e: &ConfigError) -> Self {
        Self {
            path: e.path().into(),
            line: e.position().map(|p| p.line),
            column: e.position().map(|p| p.column),
            message: e.message().into(),
        }
    }
}

impl From<&Warning> for WarningItem {
    fn from(w: &Warning) -> Self {
        Self {
            path: w.path.clone(),
            message: w.message.clone(),
        }
    }
}

impl From<&ValidatedMount> for MountItem {
    fn from(v: &ValidatedMount) -> Self {
        let mut item = Self {
            mode: "",
            at: String::new(),
            host: None,
            sensitive: None,
            resolved: None,
            kind: None,
            credentials: None,
            to_create: None,
            enclosing: None,
            show: None,
        };
        match &v.mount {
            Mount::Bind {
                host,
                at,
                access,
                sensitive,
            } => {
                item.mode = match access {
                    Access::ReadOnly => "ro",
                    Access::ReadWrite => "rw",
                };
                item.at = at.as_str().into();
                item.host = Some(host.as_str().into());
                item.sensitive = Some(*sensitive);
            }
            Mount::Volume { at } => {
                item.mode = "volume";
                item.at = at.as_str().into();
            }
            Mount::Hidden { at } => {
                item.mode = "hidden";
                item.at = at.as_str().into();
            }
            Mount::Redacted { at, show } => {
                item.mode = "redacted";
                item.at = at.as_str().into();
                item.show = Some(show.iter().map(|s| s.as_str().into()).collect());
            }
        }
        match &v.check {
            MountCheck::Bind {
                resolved,
                kind: k,
                credentials,
                to_create: tc,
            } => {
                item.resolved = Some(shown(resolved));
                item.kind = Some(kind(*k));
                item.credentials = Some(credentials.iter().map(|c| shown(c)).collect());
                item.to_create = Some(to_create(tc));
            }
            MountCheck::Volume { to_create: tc } => item.to_create = Some(to_create(tc)),
            MountCheck::Covered {
                host,
                enclosing,
                kind: k,
            } => {
                item.resolved = Some(shown(host));
                item.kind = Some(kind(*k));
                item.enclosing = Some(*enclosing);
            }
            // `MountCheck` is non-exhaustive: a kind this CLI does not know
            // is reported with what the mount itself says.
            _ => {}
        }
        item
    }
}

impl Report {
    pub fn refused(errors: Vec<ErrorItem>) -> Self {
        Self {
            schema: SCHEMA,
            ok: false,
            errors,
            warnings: vec![],
            mounts: vec![],
        }
    }

    pub fn accepted(v: &Validated) -> Self {
        Self {
            schema: SCHEMA,
            ok: true,
            errors: vec![],
            warnings: v.warnings.iter().map(WarningItem::from).collect(),
            mounts: v.mounts.iter().map(MountItem::from).collect(),
        }
    }

    /// The `--json` document: one line on `out`.
    pub fn write_json(&self, out: &mut dyn Write) -> io::Result<()> {
        serde_json::to_writer(&mut *out, self).map_err(io::Error::from)?;
        writeln!(out)
    }

    /// For a person: errors on `err`, one per line in the configuration
    /// errors' style; warnings and a summary on `out`.
    pub fn write_text(
        &self,
        name: Option<&str>,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> io::Result<()> {
        write_errors(&self.errors, err)?;
        if !self.ok {
            return Ok(());
        }
        for w in &self.warnings {
            writeln!(out, "warning: {}: {}", w.path, w.message)?;
        }
        let name = name.map_or(String::new(), |n| format!(" `{n}`"));
        let n = self.warnings.len();
        let warned = match n {
            0 => String::new(),
            1 => " (1 warning)".into(),
            n => format!(" ({n} warnings)"),
        };
        writeln!(out, "environment{name} is valid{warned}")?;
        for (i, m) in self.mounts.iter().enumerate() {
            write_mount(out, i, m)?;
        }
        Ok(())
    }
}

/// Errors for a person, one per line in the configuration errors' style.
pub fn write_errors(errors: &[ErrorItem], err: &mut dyn Write) -> io::Result<()> {
    for e in errors {
        match (e.line, e.column) {
            (Some(l), Some(c)) => {
                writeln!(err, "{} (line {l}, column {c}): {}", e.path, e.message)?;
            }
            _ => writeln!(err, "{}: {}", e.path, e.message)?,
        }
    }
    Ok(())
}

fn write_mount(out: &mut dyn Write, i: usize, m: &MountItem) -> io::Result<()> {
    let from = m
        .host
        .as_deref()
        .map_or(String::new(), |h| format!(" from {h}"));
    writeln!(out, "mounts[{i}]: {}{from} at {}", m.mode, m.at)?;
    if let (Some(r), Some(k)) = (&m.resolved, m.kind) {
        match m.enclosing {
            Some(e) => writeln!(out, "  covers {r} ({k}), brought in by mounts[{e}]")?,
            None => writeln!(out, "  resolves to {r} ({k})")?,
        }
    }
    for c in m.credentials.iter().flatten() {
        writeln!(out, "  covers credential location {c}")?;
    }
    for t in m.to_create.iter().flatten() {
        writeln!(
            out,
            "  apply will create mount point {} ({})",
            t.path, t.kind
        )?;
    }
    Ok(())
}

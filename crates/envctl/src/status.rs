//! `envctl status`. See "`envctl status [name]`" in `docs/cli.md`.
//!
//! It only looks: no lock is taken and nothing is written. One environment
//! that cannot be read is shown as an error, and the others still show.

use crate::cli::StatusArgs;
use crate::commands;
use crate::dirs::{Dirs, check_folder};
use crate::engine::ASK_LIMIT;
use crate::envfile::{EnvFile, LookupError, Target};
use crate::names;
use crate::plan::{SCHEMA, parse_name};
use crate::report::{ErrorItem, WarningItem, write_errors};
use crate::run::Context;
use crate::store;
use envctl_config::{Engine, Name};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;

/// What `status` found, as data. This is the `--json` document.
#[derive(Debug, Serialize)]
struct StatusReport {
    schema: u32,
    environments: Vec<EnvStatus>,
    warnings: Vec<WarningItem>,
}

#[derive(Debug, Serialize)]
struct EnvStatus {
    name: String,
    /// A record of what was applied exists.
    applied: bool,
    /// Both containers are running; `null` when Podman did not say.
    running: Option<bool>,
    containers: Containers,
    /// A saved plan is waiting for `apply`.
    plan_waiting: bool,
    /// `unchanged`, `changed`, `missing` or `not_applied`, by content;
    /// `null` when the environment is an error.
    file: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ssh_alias: Option<String>,
    /// `podman` or `docker`, when it could be told.
    #[serde(skip_serializing_if = "Option::is_none")]
    engine: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// `running`, `stopped`, `missing` or `unknown` for each container.
#[derive(Debug, Clone, Copy, Serialize)]
struct Containers {
    proxy: &'static str,
    workspace: &'static str,
}

const UNKNOWN: Containers = Containers {
    proxy: "unknown",
    workspace: "unknown",
};

/// `envctl status [name] [--json]`.
pub fn run(
    args: &StatusArgs,
    ctx: &Context<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<u8> {
    let report = match build(args, ctx) {
        Ok(report) => report,
        Err(items) => {
            write_errors(&items, err)?;
            return Ok(1);
        }
    };
    if args.json {
        serde_json::to_writer(&mut *out, &report).map_err(io::Error::from)?;
        writeln!(out)?;
    } else {
        report.write_text(out, err)?;
    }
    Ok(u8::from(
        report.environments.iter().any(|e| e.error.is_some()),
    ))
}

fn refused(path: &str, e: impl std::fmt::Display) -> Vec<ErrorItem> {
    vec![ErrorItem::refused(path, e)]
}

/// Whether anything is at `path`, a link included.
fn is_there(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// The environments to show: the one asked for, or every file in the
/// configuration folder and every record in the state folder, sorted.
fn environments(
    args: &StatusArgs,
    dirs: &Dirs,
    warnings: &mut Vec<WarningItem>,
) -> Result<Vec<Name>, Vec<ErrorItem>> {
    let files = dirs.config.join("environments");
    if let Some(asked) = &args.name {
        let name = parse_name(asked)?;
        let n = name.as_str();
        let has_file = is_there(&files.join(format!("{n}.toml")));
        let has_record = is_there(&dirs.state.join(n).join("applied.json"));
        if !has_file && !has_record {
            return Err(refused(
                "environment",
                format!(
                    "there is no environment `{n}`: no file `{}` and no record of what was applied",
                    files.join(format!("{n}.toml")).display()
                ),
            ));
        }
        return Ok(vec![name]);
    }

    let mut found: BTreeMap<String, Name> = BTreeMap::new();
    let mut add = |name: &str, from: &Path, what: &str| {
        match Name::new(name) {
        Ok(name) => {
            found.insert(name.as_str().to_owned(), name);
        }
        Err(e) => warnings.push(WarningItem {
            path: from.display().to_string(),
            message: format!(
                "`{name}` is not a valid environment name ({e}); skipped, because {what} is named after the environment"
            ),
        }),
    }
    };
    for entry in list(&files)? {
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if let Some(stem) = file.strip_suffix(".toml") {
            add(stem, &entry.path(), "an environment file");
        }
    }
    for entry in list(&dirs.state)? {
        let is_folder = entry.file_type().is_ok_and(|t| t.is_dir());
        if is_folder && is_there(&entry.path().join("applied.json")) {
            add(
                &entry.file_name().to_string_lossy(),
                &entry.path(),
                "a state folder",
            );
        }
    }
    Ok(found.into_values().collect())
}

/// What is in a folder; nothing if there is no such folder.
fn list(dir: &Path) -> Result<Vec<std::fs::DirEntry>, Vec<ErrorItem>> {
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => {
            return Err(refused(
                "list",
                format!("cannot list `{}`: {e}", dir.display()),
            ));
        }
    };
    read.map(|entry| {
        entry.map_err(|e| refused("list", format!("cannot list `{}`: {e}", dir.display())))
    })
    .collect()
}

/// A container of Podman's `ps`: only what is read, because Podman's
/// output is not envctl's configuration.
#[derive(Deserialize)]
struct PsItem {
    #[serde(rename = "Names")]
    names: Vec<String>,
    #[serde(rename = "State")]
    state: String,
}

/// The state of every container Podman listed, by name, or why it could
/// not be told.
fn ask_containers(
    ctx: &Context<'_>,
    args: &[String],
) -> Result<BTreeMap<String, &'static str>, String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let command = format!("podman {}", args.join(" "));
    let out = ctx
        .runner
        .run("podman", &refs, ASK_LIMIT)
        .map_err(|e| format!("podman did not answer `{command}`: {e}"))?;
    if !out.success {
        let said = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "podman did not answer `{command}`: it failed: {}",
            said.trim()
        ));
    }
    let items: Vec<PsItem> = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("cannot read what `{command}` said: {e}"))?;
    Ok(items
        .into_iter()
        .flat_map(|item| {
            let state = if item.state == "running" {
                "running"
            } else {
                "stopped"
            };
            item.names.into_iter().map(move |name| (name, state))
        })
        .collect())
}

fn build(args: &StatusArgs, ctx: &Context<'_>) -> Result<StatusReport, Vec<ErrorItem>> {
    let dirs = Dirs::resolve(&ctx.vars).map_err(|e| refused("HOME", e))?;
    // Before reading anything, as every command does.
    check_folder(&dirs.config, "configuration folder", ctx.uid)
        .map_err(|e| refused("config_dir", e))?;
    check_folder(&dirs.state, "state folder", ctx.uid).map_err(|e| refused("state_dir", e))?;

    let mut warnings = Vec::new();
    let names = environments(args, &dirs, &mut warnings)?;

    // One question to Podman for all of them.
    let containers = if names.is_empty() {
        Ok(BTreeMap::new())
    } else {
        ask_containers(
            ctx,
            &args
                .name
                .as_deref()
                .map_or_else(commands::ps_all, commands::ps),
        )
    };
    if let Err(why) = &containers {
        warnings.push(WarningItem {
            path: "podman".into(),
            message: format!("{why}; whether the containers run is unknown"),
        });
    }

    let environments = names
        .iter()
        .map(|name| env_status(name, &dirs, ctx, containers.as_ref().ok()))
        .collect();
    Ok(StatusReport {
        schema: SCHEMA,
        environments,
        warnings,
    })
}

fn env_status(
    name: &Name,
    dirs: &Dirs,
    ctx: &Context<'_>,
    states: Option<&BTreeMap<String, &'static str>>,
) -> EnvStatus {
    let n = name.as_str();
    let (containers, running) = match states {
        None => (UNKNOWN, None),
        Some(states) => {
            let of = |container: String| states.get(&container).copied().unwrap_or("missing");
            let c = Containers {
                proxy: of(names::proxy(n)),
                workspace: of(names::workspace(n)),
            };
            (c, Some(c.proxy == "running" && c.workspace == "running"))
        }
    };
    let mut status = EnvStatus {
        name: n.to_owned(),
        applied: is_there(&dirs.state.join(n).join("applied.json")),
        running,
        containers,
        plan_waiting: false,
        file: None,
        ssh_alias: None,
        engine: None,
        error: None,
    };
    if let Err(e) = fill(&mut status, name, dirs, ctx) {
        status.error = Some(e);
        status.file = None;
    }
    status
}

/// The parts that read the record, the saved plan and the file. The first
/// thing that cannot be read is the environment's error.
fn fill(status: &mut EnvStatus, name: &Name, dirs: &Dirs, ctx: &Context<'_>) -> Result<(), String> {
    let n = name.as_str();
    let record = store::read_applied_at(&dirs.state, n, ctx.uid).map_err(|e| e.to_string())?;
    status.plan_waiting = store::plan_waiting(&dirs.state, n).map_err(|e| e.to_string())?;
    if record.is_some() {
        status.ssh_alias = Some(format!("envctl-{n}"));
        status.engine = Some("podman");
    }
    let text = match EnvFile::load(&Target::Name(name.clone()), &dirs.config, ctx.uid) {
        Ok(file) => Some(file.text),
        Err(LookupError::Missing { .. }) => None,
        Err(e) => return Err(e.to_string()),
    };
    if let Some(Ok(env)) = text.as_deref().map(envctl_config::parse) {
        status.engine = Some(match env.engine {
            Engine::Docker => "docker",
            _ => "podman",
        });
    }
    status.file = Some(match (&record, &text) {
        (None, _) => "not_applied",
        (Some(_), None) => "missing",
        (Some(record), Some(text)) if record.source == *text => "unchanged",
        (Some(_), Some(_)) => "changed",
    });
    Ok(())
}

impl StatusReport {
    /// For a person: one block per environment on `out`, warnings on `err`.
    fn write_text(&self, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<()> {
        for w in &self.warnings {
            writeln!(err, "warning: {}: {}", w.path, w.message)?;
        }
        if self.environments.is_empty() {
            return writeln!(out, "No environments.");
        }
        for (i, e) in self.environments.iter().enumerate() {
            if i > 0 {
                writeln!(out)?;
            }
            e.write_text(out)?;
        }
        Ok(())
    }
}

impl EnvStatus {
    fn write_text(&self, out: &mut dyn Write) -> io::Result<()> {
        let yes_no = |b: bool| if b { "yes" } else { "no" };
        writeln!(out, "{}", self.name)?;
        writeln!(out, "  applied: {}", yes_no(self.applied))?;
        let running = self.running.map_or("unknown", yes_no);
        writeln!(
            out,
            "  running: {running} (proxy: {}, workspace: {})",
            self.containers.proxy, self.containers.workspace
        )?;
        writeln!(out, "  plan waiting: {}", yes_no(self.plan_waiting))?;
        if let Some(file) = self.file {
            let note = match file {
                "changed" => " (it differs from what was applied)",
                "missing" => " (what was applied is still recorded)",
                _ => "",
            };
            writeln!(out, "  file: {file}{note}")?;
        }
        if let Some(alias) = &self.ssh_alias {
            writeln!(out, "  ssh: {alias}")?;
        }
        if self.engine == Some("docker") {
            writeln!(out, "  engine: docker (not supported until phase 5)")?;
        }
        if let Some(error) = &self.error {
            writeln!(out, "  error: {error}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

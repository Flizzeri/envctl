//! `envctl up` and `envctl down`. See "`envctl up <name>` and `envctl down
//! <name>`" in `docs/cli.md` and "Lifecycle" in `docs/engine.md`.
//!
//! Both start from what `apply` recorded: they never make, change or remove
//! a container, a network, a volume or a key. `up` also works the plan out
//! again, so that a path that moved since `apply` is refused.

use crate::cli::NameArgs;
use crate::commands;
use crate::desired::{DMount, Desired};
use crate::diff;
use crate::dirs::Dirs;
use crate::envfile::{EnvFile, Target};
use crate::exec::{self, Failure, RUN_LIMIT, STOP_GRACE, STOP_LIMIT, StepError};
use crate::guard::inspect_ours;
use crate::names;
use crate::plan::{change_line, compute, parse_name};
use crate::report::{ErrorItem, write_errors};
use crate::run::Context;
use crate::statefiles;
use crate::store::{self, Locked};
use envctl_config::Name;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;

/// Why `up` or `down` ended early.
enum Stop {
    /// A check refused, before anything was started or stopped.
    Refused(Vec<ErrorItem>),
    /// A step failed.
    Failed(Box<Failure>),
    /// The output could not be written.
    Output(io::Error),
}

impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Self {
        Self::Output(e)
    }
}

fn refuse(path: &str, message: impl std::fmt::Display) -> Stop {
    Stop::Refused(vec![ErrorItem::refused(path, message)])
}

fn finish(result: Result<(), Stop>, err: &mut dyn Write) -> io::Result<u8> {
    match result {
        Ok(()) => Ok(0),
        Err(Stop::Refused(items)) => {
            write_errors(&items, err)?;
            Ok(1)
        }
        Err(Stop::Failed(failure)) => {
            failure.write(err)?;
            Ok(1)
        }
        Err(Stop::Output(e)) => Err(e),
    }
}

/// An environment's name and folders, and its lock, taken.
struct Opened {
    name: Name,
    dirs: Dirs,
    store: Locked,
    /// What `apply` recorded.
    record: Desired,
}

/// The environment's file, its lock and its record. `apply` is what makes
/// the record, so without one there is nothing to start or stop. With
/// `record_is_enough`, a missing or unusable file is not an obstacle when a
/// record exists: an environment whose file was deleted can still be stopped.
fn open(name_arg: &str, ctx: &Context<'_>, record_is_enough: bool) -> Result<Opened, Stop> {
    let name = parse_name(name_arg).map_err(Stop::Refused)?;
    let n = name.as_str();
    let dirs = Dirs::resolve(&ctx.vars).map_err(|e| refuse("HOME", e))?;
    // The environment must be known, as `plan` finds it, before anything is
    // made in the state folder: a mistyped name leaves nothing behind.
    if let Err(e) = EnvFile::load(&Target::Name(name.clone()), &dirs.config, ctx.uid) {
        let has_record = dirs
            .state
            .join(n)
            .join("applied.json")
            .symlink_metadata()
            .is_ok();
        if !(record_is_enough && has_record) {
            return Err(refuse("environment", e));
        }
    }
    let store = store::open(&dirs.state, n, ctx.uid).map_err(|e| refuse("state", e))?;
    let record = store
        .read_applied(n)
        .map_err(|e| refuse("applied.json", e))?
        .ok_or_else(|| {
            refuse(
                "applied.json",
                format!(
                    "`{n}` was never applied; refused, because there is nothing recorded to start or stop. Run `envctl plan {n}` and then `envctl apply {n}`"
                ),
            )
        })?
        .desired;
    Ok(Opened {
        name,
        dirs,
        store,
        record,
    })
}

/// A container of the environment, as the engine has it.
struct Container {
    name: String,
    /// `None`: there is no such container.
    running: Option<bool>,
}

/// Look at the proxy and the workspace, in that order. One that exists
/// without our labels is refused.
fn containers(ctx: &Context<'_>, env: &str) -> Result<[Container; 2], Stop> {
    let look = |name: String| -> Result<Container, Stop> {
        let item = inspect_ours(ctx.runner, commands::Kind::Container, env, &name)
            .map_err(|e| refuse(&name, e))?;
        let running = match item {
            None => None,
            Some(item) => Some(
                item.pointer("/State/Running")
                    .and_then(serde_json::Value::as_bool)
                    .ok_or_else(|| {
                        refuse(
                            &name,
                            "cannot tell whether the container is running; refused, because envctl does not guess",
                        )
                    })?,
            ),
        };
        Ok(Container { name, running })
    };
    Ok([look(names::proxy(env))?, look(names::workspace(env))?])
}

// ---- up ----

/// `envctl up <name>`.
pub fn up(
    args: &NameArgs,
    ctx: &Context<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<u8> {
    finish(start(args, ctx, out, err), err)
}

/// How a mount appears in a message, as far as its paths go: what `up`
/// holds still. A change of access or of what is shown is not a path.
fn path_key(m: &DMount) -> String {
    match m {
        DMount::Bind {
            host,
            resolved,
            kind,
            ..
        } => format!("bind from {host} (resolved {resolved}, {})", kind.word()),
        DMount::Volume { .. } => "volume".into(),
        DMount::Hidden { host, .. } => format!("hidden, covering {host}"),
        DMount::Redacted { host, .. } => format!("redacted, covering {host}"),
    }
}

/// Where the paths of the recorded mounts and the mounts worked out now
/// differ: the set of `at`s, and each mount's paths. One line each.
fn path_changes(record: &Desired, now: &Desired) -> Vec<String> {
    let keyed = |d: &Desired| -> BTreeMap<String, String> {
        d.workspace
            .mounts
            .iter()
            .map(|m| (m.at().to_owned(), path_key(m)))
            .collect()
    };
    let (was, is) = (keyed(record), keyed(now));
    let mut lines = Vec::new();
    for (at, old) in &was {
        match is.get(at) {
            None => lines.push(format!("mount at {at} is gone: it was {old}")),
            Some(new) if new != old => {
                lines.push(format!("mount at {at}: was {old}; now {new}"));
            }
            Some(_) => {}
        }
    }
    for (at, new) in &is {
        if !was.contains_key(at) {
            lines.push(format!("mount at {at} is new: {new}"));
        }
    }
    lines
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UpStep {
    StartProxy,
    WriteNotes,
    WriteWorkspaceFiles,
    StartWorkspace,
    StartRunner,
    PrepareVolumes,
}

impl UpStep {
    fn describe(self) -> &'static str {
        match self {
            Self::StartProxy => "start the proxy",
            Self::WriteNotes => "rewrite the hidden notes and redacted copies",
            Self::WriteWorkspaceFiles => {
                "rewrite sshd's settings, the managed instructions and the list of writable mounts"
            }
            Self::StartWorkspace => "start the workspace",
            Self::StartRunner => "start the runner",
            Self::PrepareVolumes => "hand the volumes to `agent`",
        }
    }
}

fn start(
    args: &NameArgs,
    ctx: &Context<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), Stop> {
    // 1 to 3. The file, the lock, the record.
    let Opened {
        name,
        dirs,
        store: _lock,
        record,
    } = open(&args.name, ctx, false)?;
    let n = name.as_str();

    // 4. The plan, worked out again: what `plan` checks, and the same
    // paths as the record.
    let computed = compute(&name, ctx).map_err(Stop::Refused)?;
    let moved = path_changes(&record, &computed.desired);
    if !moved.is_empty() {
        return Err(refuse(
            "mounts",
            format!(
                "a path changed since apply; refused, because the workspace would start on paths nobody approved. What differs:\n  {}\nRun `envctl plan {n}` and then `envctl apply {n}`.",
                moved.join("\n  ")
            ),
        ));
    }
    for change in diff::changes(Some(&record), &computed.desired) {
        writeln!(
            err,
            "warning: {} (changed since apply, not applied yet: run `envctl plan {n}`; `envctl up` starts what was applied)",
            change_line(&change)
        )?;
    }

    // `up` never changes a mode: a folder that lost group write is for
    // `apply` to fix, and the user to see in `plan`.
    for g in &computed.desired.group_write {
        writeln!(
            err,
            "warning: the folder {} (mounted at {}) has lost group write since apply, so the agent may not be able to create files at its top. `envctl up` never changes modes: run `envctl plan {n}` and then `envctl apply {n}`",
            g.path, g.at
        )?;
    }

    // 5. Both containers must be there and ours, before anything starts.
    let [proxy, workspace] = containers(ctx, n)?;
    for c in [&proxy, &workspace] {
        if c.running.is_none() {
            return Err(refuse(
                &c.name,
                format!(
                    "the container does not exist; refused, because `up` starts what `apply` made and does not make containers. Run `envctl plan {n}` and then `envctl apply {n}` to make it again"
                ),
            ));
        }
    }

    // 6 to 9. What is not running, in order.
    let mut steps = Vec::new();
    if proxy.running == Some(false) {
        steps.push(UpStep::StartProxy);
    }
    if workspace.running == Some(false) {
        // The notes and copies are what a container starts with: rewriting
        // them for one that keeps running would change nothing.
        steps.extend([
            UpStep::WriteNotes,
            UpStep::WriteWorkspaceFiles,
            UpStep::StartWorkspace,
        ]);
    }
    steps.push(UpStep::StartRunner);
    steps.push(UpStep::PrepareVolumes);

    let env_dir = dirs.state.join(n);
    let mut done = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        match run_up_step(ctx, n, &env_dir, &record, &proxy, &workspace, *step) {
            Ok(Some(line)) => done.push(line),
            Ok(None) => {}
            Err(e) => {
                return Err(Stop::Failed(Box::new(Failure {
                    heading: format!("envctl up: `{n}` was not fully started"),
                    done_label: "started",
                    done,
                    failed: (step.describe(), e),
                    not_done_label: "not started",
                    not_done: steps[i + 1..].iter().map(|s| s.describe()).collect(),
                    advice: format!(
                        "What was started is left running. Fix the cause and run `envctl up {n}` again: it starts only what is not running."
                    ),
                })));
            }
        }
    }
    if done.is_empty() {
        writeln!(
            out,
            "Environment `{n}` is already running: nothing to start."
        )?;
    } else {
        writeln!(out, "Started environment `{n}`:")?;
        for line in &done {
            writeln!(out, "  - {line}")?;
        }
    }
    Ok(())
}

/// One step of `up`. `Some` says what it did, `None` that there was
/// nothing to do.
fn run_up_step(
    ctx: &Context<'_>,
    env: &str,
    env_dir: &Path,
    record: &Desired,
    proxy: &Container,
    workspace: &Container,
    step: UpStep,
) -> Result<Option<String>, StepError> {
    match step {
        UpStep::StartProxy => {
            exec::podman(ctx, &commands::start(&proxy.name), RUN_LIMIT)?;
            Ok(Some(format!("proxy: started {}", proxy.name)))
        }
        UpStep::WriteNotes => {
            let sources = statefiles::write_notes(env_dir, &record.workspace.mounts)?;
            Ok(Some(format!(
                "hidden notes and redacted copies rewritten ({} notes, {} copies)",
                sources.hidden.len(),
                sources.redacted.len()
            )))
        }
        UpStep::WriteWorkspaceFiles => {
            statefiles::write_workspace_files(env_dir, record)?;
            Ok(Some("workspace files rewritten".into()))
        }
        UpStep::PrepareVolumes => {
            let handed = exec::prepare_volumes(ctx, env, record)?;
            Ok((!handed.is_empty())
                .then(|| format!("volumes handed to agent: {}", handed.join(", "))))
        }
        UpStep::StartWorkspace => {
            exec::podman(ctx, &commands::start(&workspace.name), RUN_LIMIT)?;
            Ok(Some(format!("workspace: started {}", workspace.name)))
        }
        UpStep::StartRunner => {
            if exec::runner_ready(ctx, env) {
                return Ok(None);
            }
            exec::start_runner(ctx, env)?;
            Ok(Some("runner: started".into()))
        }
    }
}

// ---- down ----

/// `envctl down <name>`.
pub fn down(
    args: &NameArgs,
    ctx: &Context<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<u8> {
    finish(stop(args, ctx, out), err)
}

/// Which of the two containers.
#[derive(Clone, Copy)]
enum Role {
    Workspace,
    Proxy,
}

impl Role {
    fn word(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Proxy => "proxy",
        }
    }

    fn stop_step(self) -> &'static str {
        match self {
            Self::Workspace => "stop the workspace",
            Self::Proxy => "stop the proxy",
        }
    }
}

fn stop(args: &NameArgs, ctx: &Context<'_>, out: &mut dyn Write) -> Result<(), Stop> {
    let Opened {
        name, store: _lock, ..
    } = open(&args.name, ctx, true)?;
    let n = name.as_str();
    let [proxy, workspace] = containers(ctx, n)?;

    // The workspace first, then the proxy it reaches the network through.
    let mut notes = Vec::new();
    let mut to_stop = Vec::new();
    for (role, c) in [(Role::Workspace, &workspace), (Role::Proxy, &proxy)] {
        match c.running {
            None => notes.push(format!(
                "{}: {} does not exist; nothing to stop",
                role.word(),
                c.name
            )),
            Some(false) => notes.push(format!("{}: {} was already stopped", role.word(), c.name)),
            Some(true) => to_stop.push((role, c)),
        }
    }
    let mut stopped = Vec::new();
    for (i, (role, c)) in to_stop.iter().enumerate() {
        if let Err(e) = exec::podman(ctx, &commands::stop(&c.name, STOP_GRACE), STOP_LIMIT) {
            return Err(Stop::Failed(Box::new(Failure {
                heading: format!("envctl down: `{n}` was not fully stopped"),
                done_label: "done",
                done: stopped,
                failed: (role.stop_step(), e),
                not_done_label: "not done",
                not_done: to_stop[i + 1..]
                    .iter()
                    .map(|(r, _)| r.stop_step())
                    .collect(),
                advice: format!(
                    "Fix the cause and run `envctl down {n}` again: it stops only what is running."
                ),
            })));
        }
        stopped.push(format!("{}: stopped {}", role.word(), c.name));
    }
    if !stopped.is_empty() {
        writeln!(out, "Stopped environment `{n}`:")?;
        for line in stopped.iter().chain(&notes) {
            writeln!(out, "  - {line}")?;
        }
    } else if notes.iter().all(|l| l.contains("was already stopped")) {
        writeln!(out, "Environment `{n}` is already stopped.")?;
    } else {
        writeln!(out, "Environment `{n}`: nothing to stop:")?;
        for line in &notes {
            writeln!(out, "  - {line}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

//! What `apply`, `up` and `down` share: running a `podman` command as a step
//! that can fail, starting the runner and waiting for its socket, and the
//! report of a run that stopped half way.

use crate::commands;
use crate::desired::{DMount, Desired};
use crate::engine::{ASK_LIMIT, Output, RunError};
use crate::hostwrite::HostError;
use crate::names;
use crate::run::Context;
use crate::store;
use std::io::{self, Write};
use std::time::Duration;

/// How long a command that changes something gets.
pub const RUN_LIMIT: Duration = Duration::from_secs(120);
/// How long `podman stop` gets: ten seconds of grace, and then some.
pub const STOP_LIMIT: Duration = Duration::from_secs(60);
/// The grace `podman stop` gives the workspace, in seconds.
pub const STOP_GRACE: u32 = 10;
/// How often the proxy's log and the runner's socket are looked at.
pub const POLL: Duration = Duration::from_millis(200);
/// How long the runner gets to open its socket.
pub const RUNNER_WAIT: Duration = Duration::from_secs(10);

/// A failed step: the command, if there was one, and why.
#[derive(Debug)]
pub struct StepError {
    pub command: Option<String>,
    pub reason: String,
}

impl StepError {
    pub fn new(reason: impl std::fmt::Display) -> Self {
        Self {
            command: None,
            reason: reason.to_string(),
        }
    }
}

impl From<HostError> for StepError {
    fn from(e: HostError) -> Self {
        Self::new(e)
    }
}

impl From<crate::engine::EngineError> for StepError {
    fn from(e: crate::engine::EngineError) -> Self {
        Self::new(e)
    }
}

impl From<store::StoreError> for StepError {
    fn from(e: store::StoreError) -> Self {
        Self::new(e)
    }
}

/// An argument list for a message: an empty argument as `''`.
pub fn shown(args: &[String]) -> String {
    let parts: Vec<&str> = args
        .iter()
        .map(|a| if a.is_empty() { "''" } else { a.as_str() })
        .collect();
    parts.join(" ")
}

/// Run `program` with `args`; a command that fails or does not finish is
/// the step's failure, with the command line and what the program said.
pub fn run_program(
    ctx: &Context<'_>,
    program: &str,
    args: &[String],
    limit: Duration,
) -> Result<Output, StepError> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let command = format!("{program} {}", shown(args));
    let failed = |reason: String| StepError {
        command: Some(command.clone()),
        reason,
    };
    match ctx.runner.run(program, &refs, limit) {
        Ok(out) if out.success => Ok(out),
        Ok(out) => {
            let said = String::from_utf8_lossy(&out.stderr);
            let said = said.trim();
            Err(failed(if said.is_empty() {
                format!("{program} exited with an error and said nothing")
            } else {
                format!("{program} said: {said}")
            }))
        }
        Err(RunError::TimedOut) => Err(failed("the command did not finish in time".into())),
        Err(e) => Err(failed(e.to_string())),
    }
}

/// Run `podman` with `args`.
pub fn podman(ctx: &Context<'_>, args: &[String], limit: Duration) -> Result<Output, StepError> {
    run_program(ctx, "podman", args, limit)
}

/// Whether a runner is listening, inside the workspace: only when the probe
/// exits 0. Exit 1 (none listens), exit 2 (cannot tell), any other exit and
/// a podman that cannot run are all "not ready".
pub fn runner_ready(ctx: &Context<'_>, env: &str) -> bool {
    let probe = commands::runner_probe(env);
    let refs: Vec<&str> = probe.iter().map(String::as_str).collect();
    ctx.runner
        .run("podman", &refs, ASK_LIMIT)
        .is_ok_and(|o| o.success)
}

/// Start the runner in the workspace, and probe until it answers.
pub fn start_runner(ctx: &Context<'_>, env: &str) -> Result<(), StepError> {
    podman(ctx, &commands::exec_runner(env), RUN_LIMIT)?;
    let clock = ctx.clock;
    let deadline = clock.now() + RUNNER_WAIT;
    loop {
        if runner_ready(ctx, env) {
            return Ok(());
        }
        if clock.now() >= deadline {
            return Err(StepError {
                command: Some(format!("podman {}", commands::runner_probe(env).join(" "))),
                reason: format!(
                    "the runner did not answer on its socket `{}` within {} seconds of starting it",
                    names::RUNNER_SOCKET,
                    RUNNER_WAIT.as_secs()
                ),
            });
        }
        clock.sleep(POLL);
    }
}

/// Hand each volume mount to `agent`, once: while its root is still owned by
/// root. Returns the `at` of each volume handed over. See "Getting the mounts
/// ready" in `docs/workspace.md`.
pub fn prepare_volumes(
    ctx: &Context<'_>,
    env: &str,
    desired: &Desired,
) -> Result<Vec<String>, StepError> {
    let mut handed = Vec::new();
    for mount in &desired.workspace.mounts {
        let DMount::Volume { at } = mount else {
            continue;
        };
        let ask = commands::volume_owner(env, at);
        let said = podman(ctx, &ask, RUN_LIMIT)?;
        let said = String::from_utf8_lossy(&said.stdout);
        let owner: u32 = said.trim().parse().map_err(|_| StepError {
            command: Some(format!("podman {}", shown(&ask))),
            reason: format!(
                "it printed `{}`, not a user id; refused, because envctl does not guess who owns `{at}`",
                said.trim()
            ),
        })?;
        // Anything but root's was handed over before, or is not envctl's to touch.
        if owner != 0 {
            continue;
        }
        podman(ctx, &commands::volume_chown(env, at), RUN_LIMIT)?;
        podman(ctx, &commands::volume_chmod(env, at), RUN_LIMIT)?;
        handed.push(at.clone());
    }
    Ok(handed)
}

/// What a run did, what failed and what was left.
pub struct Failure {
    /// The first line, which says what did not finish.
    pub heading: String,
    /// What the steps done are called ("done", "started").
    pub done_label: &'static str,
    pub done: Vec<String>,
    pub failed: (&'static str, StepError),
    /// What the steps left are called ("not done", "not started").
    pub not_done_label: &'static str,
    pub not_done: Vec<&'static str>,
    /// The last line: what to do about it.
    pub advice: String,
}

impl Failure {
    pub fn write(&self, err: &mut dyn Write) -> io::Result<()> {
        writeln!(err, "{}", self.heading)?;
        writeln!(err, "{}:", self.done_label)?;
        if self.done.is_empty() {
            writeln!(err, "  (nothing)")?;
        }
        for line in &self.done {
            writeln!(err, "  - {line}")?;
        }
        let (step, e) = &self.failed;
        writeln!(err, "failed:")?;
        writeln!(err, "  - {step}")?;
        if let Some(command) = &e.command {
            writeln!(err, "    command: {command}")?;
        }
        for (i, line) in e.reason.lines().enumerate() {
            writeln!(err, "    {}{line}", if i == 0 { "why: " } else { "     " })?;
        }
        writeln!(err, "{}:", self.not_done_label)?;
        if self.not_done.is_empty() {
            writeln!(err, "  (nothing)")?;
        }
        for step in &self.not_done {
            writeln!(err, "  - {step}")?;
        }
        writeln!(err, "{}", self.advice)
    }
}

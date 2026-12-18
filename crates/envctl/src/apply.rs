//! `envctl apply`: make the environment match the saved plan, after checking
//! that it still can. See "`envctl apply <name>`" in `docs/cli.md` and
//! "Lifecycle" in `docs/engine.md`.
//!
//! The order is: the lock, the saved plan, the plan worked out again and
//! compared, the images, `podman`'s path, what exists on the engine, the
//! question. Only then are steps run, each of them safe to repeat.

use crate::cli::ApplyArgs;
use crate::commands::{self, Kind, WorkspaceInputs};
use crate::desired::{AccessName, Applied, DMount, Desired, GroupWrite, KindName};
use crate::diff::{self, Cost};
use crate::dirs::Dirs;
use crate::engine::{ASK_LIMIT, Output, ask_podman};
use crate::envfile::{EnvFile, Target};
use crate::exec::{self, Failure, POLL, RUN_LIMIT, STOP_GRACE, STOP_LIMIT, StepError};
use crate::guard::{Presence, check_ours, missing_containers};
use crate::hostwrite::{self, HostError};
use crate::names;
use crate::plan::{Computed, PlanReport, change_line, compute, parse_name};
use crate::report::{ErrorItem, write_errors};
use crate::run::Context;
use crate::sshentry::{render_ssh_config, ssh_entry};
use crate::statefiles::{self, Sources};
use crate::store::{self, Locked};
use crate::volumes::{Numbering, assign_volumes};
use envctl_config::Name;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long `ssh-keygen` gets.
const KEYGEN_LIMIT: Duration = Duration::from_secs(30);
/// How long the proxy gets to say it reloaded its list.
const RELOAD_WAIT: Duration = Duration::from_secs(5);

/// `envctl apply <name>`: the exit code, or the failure to write the output.
pub fn run(
    args: &ApplyArgs,
    ctx: &Context<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<u8> {
    match apply(args, ctx, out, err) {
        Ok(()) => Ok(0),
        Err(Stop::Refused(items)) => {
            write_errors(&items, err)?;
            Ok(1)
        }
        Err(Stop::NotApplied) => {
            writeln!(err, "envctl apply: not applied; nothing was changed")?;
            Ok(1)
        }
        Err(Stop::Failed(failure)) => {
            failure.write(err)?;
            Ok(1)
        }
        Err(Stop::Output(e)) => Err(e),
    }
}

/// Why `apply` ended without applying.
enum Stop {
    /// A check refused, before anything was changed.
    Refused(Vec<ErrorItem>),
    /// The user said no.
    NotApplied,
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

// ---- the checks ----

/// How the saved plan differs from the one worked out now: one line each,
/// or nothing when they agree. Volume numbers are the record's and are not
/// compared. A mount point that exists already, made by an earlier run, is
/// not a difference; one that the plan did not list is.
fn differences(saved: &Desired, now: &Desired) -> Vec<String> {
    let (mut saved, mut now) = (saved.clone(), now.clone());
    saved.volumes = None;
    now.volumes = None;
    if now.to_create.iter().all(|t| saved.to_create.contains(t)) {
        saved.to_create.clone_from(&now.to_create);
    }
    // Likewise a folder that has group write by now: less to do.
    if now
        .group_write
        .iter()
        .all(|g| saved.group_write.contains(g))
    {
        saved.group_write.clone_from(&now.group_write);
    }
    if saved == now {
        return vec![];
    }
    let mut lines: Vec<String> = Vec::new();
    let to_create = (saved.to_create.clone(), now.to_create.clone());
    saved.to_create.clear();
    now.to_create.clear();
    let group_write = (saved.group_write.clone(), now.group_write.clone());
    saved.group_write.clear();
    now.group_write.clear();
    lines.extend(diff::changes(Some(&saved), &now).iter().map(change_line));
    if to_create.0 != to_create.1 {
        let list = |items: &[crate::desired::ToCreate]| {
            let paths: Vec<&str> = items.iter().map(|t| t.path.as_str()).collect();
            if paths.is_empty() {
                "none".to_owned()
            } else {
                paths.join(", ")
            }
        };
        lines.push(format!(
            "mount points to create: planned {}, now {}",
            list(&to_create.0),
            list(&to_create.1)
        ));
    }
    if group_write.0 != group_write.1 {
        let list = |items: &[GroupWrite]| {
            let paths: Vec<&str> = items.iter().map(|g| g.path.as_str()).collect();
            if paths.is_empty() {
                "none".to_owned()
            } else {
                paths.join(", ")
            }
        };
        lines.push(format!(
            "host folders to make group-writable: planned {}, now {}",
            list(&group_write.0),
            list(&group_write.1)
        ));
    }
    if lines.is_empty() {
        lines.push("the environment's name, engine or schema differs".into());
    }
    lines
}

/// The line for an environment file that is not the text `plan` saw.
fn text_line(saved: &str, now: &str) -> Option<String> {
    (saved != now).then(|| "the environment file's text changed since `plan` read it".to_owned())
}

fn mismatch(name: &str, lines: &[String]) -> String {
    format!(
        "the saved plan is not what `plan` works out now; refused, because what was approved is what gets applied. What differs:\n  {}\nRun `envctl plan {name}` again, and then `envctl apply {name}`.",
        lines.join("\n  ")
    )
}

/// Refuse unless the image is there.
fn require_image(ctx: &Context<'_>, image: &str, missing: &str) -> Result<(), Stop> {
    let args = commands::image_exists(image);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match ctx.runner.run("podman", &refs, ASK_LIMIT) {
        Ok(out) if out.success => Ok(()),
        Ok(_) => Err(refuse("image", format!("the image `{image}` {missing}"))),
        Err(e) => Err(refuse(
            "image",
            format!(
                "podman did not answer `podman {}`: {e}; refused, because envctl cannot tell whether the image `{image}` exists",
                args.join(" ")
            ),
        )),
    }
}

/// What the engine has of an environment, before anything is changed.
#[derive(Default)]
struct Inventory {
    present: BTreeMap<String, Presence>,
    proxy_running: bool,
}

impl Inventory {
    fn ours(&self, name: &str) -> bool {
        self.present.get(name) == Some(&Presence::Ours)
    }

    fn set(&mut self, name: &str, presence: Presence) {
        self.present.insert(name.to_owned(), presence);
    }
}

/// Look at each resource: refuse one that exists without our labels.
fn inventory(ctx: &Context<'_>, env: &str, items: &[(Kind, String)]) -> Result<Inventory, Stop> {
    let mut found = Inventory::default();
    for (kind, name) in items {
        let presence = check_ours(ctx.runner, *kind, env, name).map_err(|e| refuse(name, e))?;
        found.set(name, presence);
    }
    let proxy = names::proxy(env);
    if found.ours(&proxy) {
        let args = commands::inspect(Kind::Container, &proxy);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let text = ask_podman(ctx.runner, &refs, ASK_LIMIT).map_err(|e| refuse(&proxy, e))?;
        let value: serde_json::Value = serde_json::from_slice(&text).map_err(|e| {
            refuse(
                &proxy,
                format!("cannot read what `podman {}` said: {e}", args.join(" ")),
            )
        })?;
        found.proxy_running = value
            .pointer("/0/State/Running")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| {
                refuse(
                    &proxy,
                    "cannot tell whether the proxy is running; refused, because envctl does not guess",
                )
            })?;
    }
    Ok(found)
}

/// Whether a host path the plan checks lies strictly inside one of the
/// environment's `rw` folder mounts. The agent can change such a path.
fn inside_a_writable_mount(desired: &Desired) -> bool {
    let writable: Vec<&Path> = desired
        .workspace
        .mounts
        .iter()
        .filter_map(|m| match m {
            DMount::Bind {
                access: AccessName::Rw,
                kind: KindName::Directory,
                resolved,
                ..
            } => Some(Path::new(resolved)),
            _ => None,
        })
        .collect();
    let checked = desired
        .workspace
        .mounts
        .iter()
        .filter_map(|m| match m {
            DMount::Bind { resolved, .. } => Some(resolved.as_str()),
            DMount::Hidden { host, .. } | DMount::Redacted { host, .. } => Some(host.as_str()),
            DMount::Volume { .. } => None,
        })
        .chain(desired.to_create.iter().map(|t| t.path.as_str()));
    checked.into_iter().any(|path| {
        let path = Path::new(path);
        writable.iter().any(|w| path != *w && path.starts_with(w))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    /// A first apply, a restart or a rebuild: the workspace is recreated.
    Full,
    /// Only the environment file's text changed: only the record is rewritten.
    TextOnly,
    /// Only the allow-list and the SSH entry changed.
    Live,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    RemoveWorkspace,
    Revalidate,
    GroupWrite,
    CreateMountPoints,
    WritePolicy,
    WriteNotes,
    WriteWorkspaceFiles,
    PrepareClaude,
    CreateKeys,
    CreateNetworks,
    CreateVolumes,
    CreateSecrets,
    ProxyUp,
    RunWorkspace,
    StartRunner,
    PrepareVolumes,
    ReloadPolicy,
    WriteRecord,
    WriteSshConfig,
    DeletePlan,
}

impl Step {
    fn describe(self) -> &'static str {
        match self {
            Self::RemoveWorkspace => "stop and remove the workspace and its secrets",
            Self::Revalidate => "check the plan again, with the workspace stopped",
            Self::GroupWrite => "add group write to the `rw` folders on the host",
            Self::CreateMountPoints => "create the mount points on the host",
            Self::WritePolicy => "write the proxy's allow-list",
            Self::WriteNotes => "write the hidden notes and redacted copies",
            Self::WriteWorkspaceFiles => {
                "write sshd's settings, the managed instructions and the list of writable mounts"
            }
            Self::PrepareClaude => "prepare the projects' `.claude` folders",
            Self::CreateKeys => "create the SSH keys and pin the host key",
            Self::CreateNetworks => "create the networks",
            Self::CreateVolumes => "create the volumes",
            Self::CreateSecrets => "create the secrets",
            Self::ProxyUp => "start the proxy",
            Self::RunWorkspace => "start the workspace",
            Self::StartRunner => "start the runner",
            Self::PrepareVolumes => "hand the volumes to `agent`",
            Self::ReloadPolicy => "write the allow-list and reload it in the proxy",
            Self::WriteRecord => "record what was applied",
            Self::WriteSshConfig => "write the SSH entries",
            Self::DeletePlan => "delete the saved plan",
        }
    }
}

fn steps(flow: Flow, allow_changed: bool, second_check: bool, group_write: bool) -> Vec<Step> {
    let mut all = Vec::new();
    match flow {
        Flow::Full => {
            all.push(Step::RemoveWorkspace);
            if second_check {
                all.push(Step::Revalidate);
            }
            if group_write {
                all.push(Step::GroupWrite);
            }
            all.extend([
                Step::CreateMountPoints,
                Step::WritePolicy,
                Step::WriteNotes,
                Step::WriteWorkspaceFiles,
                Step::PrepareClaude,
                Step::CreateKeys,
                Step::CreateNetworks,
                Step::CreateVolumes,
                Step::CreateSecrets,
                Step::ProxyUp,
                Step::RunWorkspace,
                Step::StartRunner,
                Step::PrepareVolumes,
            ]);
        }
        Flow::TextOnly => {}
        Flow::Live => {
            if group_write {
                all.push(Step::GroupWrite);
            }
            if allow_changed {
                all.push(Step::ReloadPolicy);
            }
        }
    }
    all.push(Step::WriteRecord);
    if flow != Flow::TextOnly {
        all.push(Step::WriteSshConfig);
    }
    all.push(Step::DeletePlan);
    all
}

/// Everything the checks found and the steps need.
struct Apply<'a, 'b> {
    ctx: &'a Context<'b>,
    name: Name,
    dirs: Dirs,
    store: Locked,
    podman: PathBuf,
    saved: Desired,
    /// The environment file's text the saved plan saw.
    saved_text: String,
    /// The plan as last worked out: the saved one, unless a second check
    /// found fewer mount points to make.
    current: Desired,
    numbering: Numbering,
    found: Inventory,
    sources: Sources,
    /// The environment file's text, as the last check read it.
    env_text: String,
    claude: BTreeMap<String, commands::ProjectClaude>,
    /// What to tell the user besides the steps.
    notes: Vec<String>,
}

fn apply(
    args: &ApplyArgs,
    ctx: &Context<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), Stop> {
    let name = parse_name(&args.name).map_err(Stop::Refused)?;
    let n = name.as_str();
    let dirs = Dirs::resolve(&ctx.vars).map_err(|e| refuse("HOME", e))?;

    // The environment must exist, found as `plan` finds it, before anything
    // is made in the state folder.
    EnvFile::load(&Target::Name(name.clone()), &dirs.config, ctx.uid)
        .map_err(|e| refuse("environment", e))?;
    // 1. The lock, for the whole run.
    let store = store::open(&dirs.state, n, ctx.uid).map_err(|e| refuse("state", e))?;
    // 2. The saved plan.
    let saved_plan = store
        .read_plan(n)
        .map_err(|e| refuse("plan.json", e))?
        .ok_or_else(|| {
            refuse(
                "plan.json",
                format!(
                    "there is no saved plan for `{n}`; refused, because apply applies a plan. Run `envctl plan {n}` first"
                ),
            )
        })?;
    // 3 and 4. The plan, worked out again, and compared.
    let computed = compute(&name, ctx).map_err(Stop::Refused)?;
    let saved = saved_plan.desired;
    let saved_text = saved_plan.source;
    let mut lines = differences(&saved, &computed.desired);
    lines.extend(text_line(&saved_text, &computed.checked.source));
    if !lines.is_empty() {
        return Err(refuse("plan.json", mismatch(n, &lines)));
    }
    let applied = store
        .read_applied(n)
        .map_err(|e| refuse("applied.json", e))?;
    // 5. Both images.
    require_image(
        ctx,
        names::PROXY_IMAGE,
        "does not exist; refused. Build it with `just proxy-image`",
    )?;
    let image = computed.desired.workspace.image.clone();
    require_image(
        ctx,
        &image,
        "is not built yet; refused. The workspace image comes with the workspace image work, and apply cannot start a workspace without it",
    )?;
    // 6. Podman's full path, for the SSH entry.
    let podman = ctx
        .podman
        .as_deref()
        .filter(|p| p.is_absolute())
        .ok_or_else(|| {
            refuse(
                "podman",
                "podman was not found in `PATH` (as an absolute folder's file); refused, because the SSH entry needs its full path, and `ssh` may run with another `PATH`",
            )
        })?
        .to_path_buf();

    let mut report = computed.report(applied.as_ref().map(|a| &a.desired));
    // A container removed by hand since `plan` is part of what is applied.
    if applied.is_some() {
        let missing = missing_containers(ctx.runner, n).map_err(|e| refuse("podman", e))?;
        report.add_missing_containers(&missing);
        report.add_text_change(applied.as_ref(), &computed.checked.source);
    }
    if report.changes.is_empty() {
        store.delete_plan().map_err(|e| refuse("plan.json", e))?;
        writeln!(
            out,
            "Environment `{n}`: nothing to change; removed the saved plan."
        )?;
        return Ok(());
    }
    let text_only = report.changes.iter().all(|c| c.kind == "file_text_changed");
    let flow = if text_only {
        Flow::TextOnly
    } else if applied.is_none()
        || report
            .changes
            .iter()
            .any(|c| matches!(c.cost, Cost::Create | Cost::Restart | Cost::Rebuild))
    {
        Flow::Full
    } else {
        Flow::Live
    };
    let allow_changed = report.changes.iter().any(|c| c.kind.starts_with("allow_"));

    // What exists on the engine: anything of ours is reused, anything that
    // is not is refused, and all of it before the question.
    let previous = applied
        .as_ref()
        .and_then(|a| a.desired.volumes.clone())
        .unwrap_or_default();
    let wanted: Vec<String> = computed
        .desired
        .workspace
        .mounts
        .iter()
        .filter_map(|m| match m {
            DMount::Volume { at } => Some(at.clone()),
            _ => None,
        })
        .collect();
    let numbering = assign_volumes(&previous, &wanted);
    let items = match flow {
        Flow::Full => resource_list(n, &numbering),
        Flow::TextOnly => vec![],
        Flow::Live if allow_changed => vec![(Kind::Container, names::proxy(n))],
        Flow::Live => vec![],
    };
    let found = inventory(ctx, n, &items)?;
    // The SSH entries are written from every record: one that cannot be
    // read is found now, not after the record of this run is written.
    store::applied_records(&dirs.state, ctx.uid)
        .map_err(|e| refuse("applied.json", format!("{e}")))?;

    // The folders `apply` will change must still be what `plan` listed: a
    // folder of the user's, not reached through a link.
    for g in &computed.desired.group_write {
        hostwrite::check_own_folder(Path::new(&g.path), ctx.uid)
            .map_err(|e| refuse(&format!("mount at {}", g.at), e))?;
    }

    confirm(args, ctx, &store, report, out, err)?;

    let second_check = inside_a_writable_mount(&computed.desired);
    let plan = steps(
        flow,
        allow_changed,
        second_check,
        !computed.desired.group_write.is_empty(),
    );
    let env_text = computed.checked.source.clone();
    let Computed { desired, .. } = computed;
    let mut run = Apply {
        ctx,
        name,
        dirs,
        store,
        podman,
        saved,
        saved_text,
        current: desired,
        numbering,
        found,
        sources: Sources::default(),
        env_text,
        claude: BTreeMap::new(),
        notes: Vec::new(),
    };
    run.run_steps(&plan, out)
}

/// The networks, volumes, secrets and containers of a full apply, in the
/// order they are asked about.
fn resource_list(env: &str, numbering: &Numbering) -> Vec<(Kind, String)> {
    let mut volumes: Vec<u32> = numbering.assigned.values().copied().collect();
    volumes.sort_unstable();
    let mut items = vec![
        (Kind::Network, names::internal_network(env)),
        (Kind::Network, names::egress_network(env)),
    ];
    items.extend(
        volumes
            .iter()
            .map(|n| (Kind::Volume, names::volume(env, *n))),
    );
    items.extend([
        (Kind::Volume, names::claude_volume(env)),
        (Kind::Secret, names::hostkey_secret(env)),
        (Kind::Secret, names::authkey_secret(env)),
        (Kind::Container, names::proxy(env)),
        (Kind::Container, names::workspace(env)),
    ]);
    items
}

/// Show the plan on a terminal and ask. Without a terminal, `--yes` is
/// needed. `--yes` skips only the question.
fn confirm(
    args: &ApplyArgs,
    ctx: &Context<'_>,
    store: &Locked,
    mut report: PlanReport,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), Stop> {
    let n = args.name.as_str();
    if !ctx.is_terminal {
        if args.yes {
            return Ok(());
        }
        return Err(refuse(
            "--yes",
            format!(
                "there is no terminal to ask on; refused, because apply needs `--yes` without one. Nothing was changed. Run `envctl apply {n} --yes` to apply the saved plan"
            ),
        ));
    }
    report.saved = Some(store.plan_path().display().to_string());
    report.write_text(out, err)?;
    if args.yes {
        return Ok(());
    }
    write!(out, "\nApply these changes to {n}? [y/N] ")?;
    out.flush()?;
    let answer = ctx.input.read_line()?.unwrap_or_default();
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Ok(()),
        _ => Err(Stop::NotApplied),
    }
}

// ---- the steps ----

impl Apply<'_, '_> {
    fn env(&self) -> &str {
        self.name.as_str()
    }

    fn env_dir(&self) -> PathBuf {
        self.dirs.state.join(self.env())
    }

    fn run_steps(&mut self, plan: &[Step], out: &mut dyn Write) -> Result<(), Stop> {
        let mut done = Vec::new();
        for (i, step) in plan.iter().enumerate() {
            match self.step(*step) {
                Ok(detail) if detail.is_empty() => done.push(step.describe().to_owned()),
                Ok(detail) => done.push(format!("{}: {detail}", step.describe())),
                Err(e) => {
                    let n = self.env();
                    return Err(Stop::Failed(Box::new(Failure {
                        heading: format!("envctl apply: `{n}` was not fully applied"),
                        done_label: "done",
                        done,
                        failed: (step.describe(), e),
                        not_done_label: "not done",
                        not_done: plan[i + 1..].iter().map(|s| s.describe()).collect(),
                        advice: format!(
                            "No record was written and the saved plan is kept. Every step is safe to repeat: fix the cause and run `envctl apply {n}` again, or `envctl plan {n}` first if it says the plan changed."
                        ),
                    })));
                }
            }
        }
        writeln!(out, "Applied environment `{}`:", self.env())?;
        for line in &done {
            writeln!(out, "  - {line}")?;
        }
        for note in &self.notes {
            writeln!(out, "{note}")?;
        }
        Ok(())
    }

    fn step(&mut self, step: Step) -> Result<String, StepError> {
        match step {
            Step::RemoveWorkspace => self.remove_workspace(),
            Step::Revalidate => self.revalidate(),
            Step::GroupWrite => self.group_write(),
            Step::CreateMountPoints => self.create_mount_points(),
            Step::WritePolicy => {
                let path = statefiles::write_policy(&self.env_dir(), &self.current.proxy.allow)?;
                Ok(path.display().to_string())
            }
            Step::WriteNotes => {
                self.sources =
                    statefiles::write_notes(&self.env_dir(), &self.current.workspace.mounts)?;
                Ok(format!(
                    "{} notes, {} redacted copies",
                    self.sources.hidden.len(),
                    self.sources.redacted.len()
                ))
            }
            Step::WriteWorkspaceFiles => {
                let dir = statefiles::write_workspace_files(&self.env_dir(), &self.current)?;
                Ok(dir.display().to_string())
            }
            Step::PrepareVolumes => {
                let handed = exec::prepare_volumes(self.ctx, self.env(), &self.current)?;
                Ok(format!("{} handed over", handed.len()))
            }
            Step::PrepareClaude => {
                self.claude =
                    statefiles::project_claude(&self.env_dir(), &self.current.workspace.mounts)?;
                Ok(String::new())
            }
            Step::CreateKeys => self.create_keys(),
            Step::CreateNetworks => {
                let env = self.env().to_owned();
                self.create_all(
                    Kind::Network,
                    &[
                        (
                            names::internal_network(&env),
                            commands::network_create(&env, true),
                        ),
                        (
                            names::egress_network(&env),
                            commands::network_create(&env, false),
                        ),
                    ],
                )
            }
            Step::CreateVolumes => {
                let env = self.env().to_owned();
                let mut numbers: Vec<u32> = self.numbering.assigned.values().copied().collect();
                numbers.sort_unstable();
                let mut wanted: Vec<String> =
                    numbers.iter().map(|n| names::volume(&env, *n)).collect();
                wanted.push(names::claude_volume(&env));
                let items: Vec<_> = wanted
                    .into_iter()
                    .map(|v| {
                        let cmd = commands::volume_create(&env, &v);
                        (v, cmd)
                    })
                    .collect();
                self.create_all(Kind::Volume, &items)
            }
            Step::CreateSecrets => {
                let (env, dir) = (self.env().to_owned(), self.env_dir());
                self.create_all(
                    Kind::Secret,
                    &[
                        (
                            names::hostkey_secret(&env),
                            commands::secret_create(
                                &env,
                                &names::hostkey_secret(&env),
                                &dir.join("ssh_host_ed25519_key"),
                            ),
                        ),
                        (
                            names::authkey_secret(&env),
                            commands::secret_create(
                                &env,
                                &names::authkey_secret(&env),
                                &dir.join("id_ed25519.pub"),
                            ),
                        ),
                    ],
                )
            }
            Step::ProxyUp => self.proxy_up(),
            Step::RunWorkspace => self.run_workspace(),
            Step::StartRunner => self.start_runner(),
            Step::ReloadPolicy => self.reload_policy(),
            Step::WriteRecord => self.write_record(),
            Step::WriteSshConfig => self.write_ssh_config(),
            Step::DeletePlan => {
                self.store.delete_plan()?;
                Ok(String::new())
            }
        }
    }

    /// Run `podman` with `args`; a command that fails or does not finish is
    /// the step's failure, with the command line and what Podman said.
    fn podman(&self, args: &[String], limit: Duration) -> Result<Output, StepError> {
        exec::podman(self.ctx, args, limit)
    }

    fn run_program(
        &self,
        program: &str,
        args: &[String],
        limit: Duration,
    ) -> Result<Output, StepError> {
        exec::run_program(self.ctx, program, args, limit)
    }

    /// 1. Stop and remove the workspace, and with it both secrets.
    fn remove_workspace(&mut self) -> Result<String, StepError> {
        let ws = names::workspace(self.env());
        if !self.found.ours(&ws) {
            return Ok("there is none".into());
        }
        self.podman(&commands::stop(&ws, STOP_GRACE), STOP_LIMIT)?;
        self.podman(&commands::rm(&ws), RUN_LIMIT)?;
        self.found.set(&ws, Presence::Absent);
        for secret in [
            names::hostkey_secret(self.env()),
            names::authkey_secret(self.env()),
        ] {
            if self.found.ours(&secret) {
                self.podman(&commands::secret_rm(&secret), RUN_LIMIT)?;
                self.found.set(&secret, Presence::Absent);
            }
        }
        Ok("removed".into())
    }

    /// 2. With the workspace stopped: the plan, worked out and compared again.
    fn revalidate(&mut self) -> Result<String, StepError> {
        let n = self.env().to_owned();
        let stopped = "the workspace is stopped";
        let again = format!("Run `envctl plan {n}` again, and then `envctl apply {n}`.");
        let now = compute(&self.name, self.ctx).map_err(|errors| {
            let all: Vec<String> = errors
                .iter()
                .map(|e| format!("{}: {}", e.path, e.message))
                .collect();
            StepError::new(format!(
                "{stopped}, and the plan cannot be worked out again: {}\n{again}",
                all.join("; ")
            ))
        })?;
        let mut lines = differences(&self.saved, &now.desired);
        lines.extend(text_line(&self.saved_text, &now.checked.source));
        if !lines.is_empty() {
            return Err(StepError::new(format!(
                "{stopped}, and what was approved no longer holds: a path changed since the first check, and nothing is started on it. What differs:\n  {}\n{again}",
                lines.join("\n  ")
            )));
        }
        self.env_text = now.checked.source.clone();
        self.current = now.desired;
        Ok(String::new())
    }

    /// The `rw` folders the plan lists get group write, so that `claude` can
    /// create files at their top. No other bit changes.
    fn group_write(&mut self) -> Result<String, StepError> {
        let mut changed = 0;
        for g in &self.current.group_write {
            if hostwrite::add_group_write(Path::new(&g.path), self.ctx.uid)? {
                changed += 1;
            }
        }
        Ok(format!("{changed} changed"))
    }

    /// 3. The mount points the plan lists, and nothing else on the host.
    fn create_mount_points(&mut self) -> Result<String, StepError> {
        let mut made = 0;
        for point in &self.current.to_create {
            if hostwrite::create_mount_point(Path::new(&point.path), point.kind)? {
                made += 1;
            }
        }
        Ok(format!("{made} made"))
    }

    /// 7. The key pairs, only when absent; and the pinned host key.
    fn create_keys(&mut self) -> Result<String, StepError> {
        let (env, dir) = (self.env().to_owned(), self.env_dir());
        let mut made = 0;
        for (file, role) in [("id_ed25519", "client"), ("ssh_host_ed25519_key", "host")] {
            let private = dir.join(file);
            let public = dir.join(format!("{file}.pub"));
            match (exists(&private)?, exists(&public)?) {
                (true, true) => {}
                (false, false) => {
                    let args = [
                        "-q",
                        "-t",
                        "ed25519",
                        "-N",
                        "",
                        "-C",
                        &format!("envctl-{env}-{role}"),
                        "-f",
                        &private.display().to_string(),
                    ]
                    .map(str::to_owned);
                    self.run_program("ssh-keygen", &args, KEYGEN_LIMIT)?;
                    made += 1;
                }
                (has_private, _) => {
                    let (have, lack) = if has_private {
                        (&private, &public)
                    } else {
                        (&public, &private)
                    };
                    return Err(StepError::new(format!(
                        "`{}` exists but `{}` does not; refused, because envctl does not guess which one is right. Remove `{}` and run apply again to make a new pair",
                        have.display(),
                        lack.display(),
                        have.display()
                    )));
                }
            }
            if !exists(&private)? || !exists(&public)? {
                return Err(StepError::new(format!(
                    "ssh-keygen did not make `{}`",
                    private.display()
                )));
            }
            std::fs::set_permissions(
                &private,
                std::os::unix::fs::PermissionsExt::from_mode(0o600),
            )
            .map_err(|source| HostError::Io {
                action: "set the mode of",
                path: private.clone(),
                source,
            })?;
        }
        let host_public = dir.join("ssh_host_ed25519_key.pub");
        let text = std::fs::read_to_string(&host_public).map_err(|source| HostError::Io {
            action: "read",
            path: host_public.clone(),
            source,
        })?;
        let line = statefiles::known_hosts(&env, &text)?;
        hostwrite::write_atomic(&dir.join("known_hosts"), line.as_bytes(), 0o600)?;
        Ok(if made == 0 {
            "kept the keys that exist".into()
        } else {
            format!("{made} key pairs made")
        })
    }

    /// Create each of `items` (name, command) that is not there.
    fn create_all(
        &mut self,
        kind: Kind,
        items: &[(String, Vec<String>)],
    ) -> Result<String, StepError> {
        let (mut made, mut kept) = (0, 0);
        for (name, command) in items {
            if self.found.ours(name) {
                kept += 1;
                continue;
            }
            self.podman(command, RUN_LIMIT)?;
            self.found.set(name, Presence::Ours);
            made += 1;
        }
        Ok(format!("{} {made} made, {kept} kept", kind.word()))
    }

    /// 10. The proxy: made, started, or told to reload.
    fn proxy_up(&mut self) -> Result<String, StepError> {
        let proxy = names::proxy(self.env());
        if !self.found.ours(&proxy) {
            let command = commands::proxy_run(self.env(), &self.dirs.state)?;
            self.podman(&command, RUN_LIMIT)?;
            self.found.set(&proxy, Presence::Ours);
            self.found.proxy_running = true;
            return Ok("started".into());
        }
        if !self.found.proxy_running {
            self.podman(&commands::start(&proxy), RUN_LIMIT)?;
            self.found.proxy_running = true;
            return Ok("it existed, stopped: started it; it reads the new list".into());
        }
        self.reload_proxy()?;
        Ok("it was running: it reloaded the new list".into())
    }

    /// 11. The workspace.
    fn run_workspace(&mut self) -> Result<String, StepError> {
        let inputs = WorkspaceInputs {
            volumes: self.numbering.assigned.clone(),
            hidden: self.sources.hidden.clone(),
            redacted: self.sources.redacted.clone(),
            project_claude: self.claude.clone(),
            workspace_dir: Some(self.env_dir().join("workspace")),
        };
        let command = commands::workspace_run(self.env(), &self.current, &inputs)?;
        self.podman(&command, RUN_LIMIT)?;
        Ok(String::new())
    }

    /// 12. The runner, and its socket.
    fn start_runner(&mut self) -> Result<String, StepError> {
        exec::start_runner(self.ctx, self.env())?;
        Ok(String::new())
    }

    /// Live: rewrite the file, and tell the proxy if it is running.
    fn reload_policy(&mut self) -> Result<String, StepError> {
        statefiles::write_policy(&self.env_dir(), &self.current.proxy.allow)?;
        if !self.found.proxy_running {
            self.notes.push(
                "The proxy is not running: the new allow-list takes effect at the next `up`."
                    .into(),
            );
            return Ok("the proxy is not running".into());
        }
        self.reload_proxy()?;
        Ok("the proxy reloaded it".into())
    }

    /// Read the proxy's log from a second, send `HUP`, and wait for events
    /// past the ones already there. Any new `reload_failed` fails.
    fn reload_proxy(&mut self) -> Result<(), StepError> {
        let proxy = names::proxy(self.env());
        let clock = self.ctx.clock;
        let since = clock.now().as_secs();
        let read = |this: &Self| -> Result<Vec<Reload>, StepError> {
            let logs = this.podman(&commands::logs_since(&proxy, since), ASK_LIMIT)?;
            let text = format!(
                "{}\n{}",
                String::from_utf8_lossy(&logs.stdout),
                String::from_utf8_lossy(&logs.stderr)
            );
            Ok(reload_events(&text))
        };
        // An event logged in the same second, before the signal, is not
        // an answer to it.
        let seen = read(self)?.len();
        self.podman(&commands::kill_hup(self.env()), RUN_LIMIT)?;
        let deadline = clock.now() + RELOAD_WAIT;
        loop {
            let events = read(self)?;
            if events.len() > seen {
                let new = &events[seen..];
                let failure = new.iter().find_map(|e| match e {
                    Reload::Failed(why) => Some(why),
                    Reload::Done => None,
                });
                return match failure {
                    Some(why) => Err(StepError::new(format!(
                        "the proxy logged `reload_failed` and kept its old allow-list: {why}"
                    ))),
                    None => Ok(()),
                };
            }
            if clock.now() >= deadline {
                return Err(StepError::new(format!(
                    "the proxy logged neither `reload` nor `reload_failed` within {} seconds of the signal",
                    RELOAD_WAIT.as_secs()
                )));
            }
            clock.sleep(POLL);
        }
    }

    /// The record: the saved plan, with the volume numbers.
    fn write_record(&mut self) -> Result<String, StepError> {
        let mut record = self.saved.clone();
        let source = self.env_text.clone();
        let mut volumes = self.numbering.assigned.clone();
        volumes.extend(self.numbering.kept_unused.clone());
        record.volumes = Some(volumes);
        self.store.write_applied(&Applied {
            desired: record,
            source,
        })?;
        for (at, n) in &self.numbering.kept_unused {
            self.notes.push(format!(
                "The volume `{}` for `{at}` is no longer used and is kept.",
                names::volume(self.env(), *n)
            ));
        }
        Ok(String::new())
    }

    /// `ssh_config`, from every record of what was applied.
    fn write_ssh_config(&mut self) -> Result<String, StepError> {
        let records = store::applied_records(&self.dirs.state, self.ctx.uid)?;
        let mut entries = Vec::new();
        for record in &records {
            let entry = ssh_entry(
                &record.name,
                &self.podman,
                &self.dirs.state,
                record.ssh.kex.kex(),
            )?;
            entries.push((record.name.clone(), entry));
        }
        let path = self.dirs.state.join("ssh_config");
        hostwrite::write_atomic(&path, render_ssh_config(&entries).as_bytes(), 0o600)?;
        Ok(format!("{} environments", entries.len()))
    }
}

/// Whether `path` exists, as itself: a link is refused.
fn exists(path: &Path) -> Result<bool, StepError> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(true),
        Ok(_) => Err(StepError::new(format!(
            "`{}` is not a regular file; refused",
            path.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(HostError::Io {
            action: "inspect",
            path: path.to_path_buf(),
            source,
        }
        .into()),
    }
}

/// What the proxy said about a reload.
enum Reload {
    Done,
    Failed(String),
}

/// Every `reload` and `reload_failed` event in the proxy's log, in order:
/// one JSON object per line, `event` naming it. Anything else is skipped.
fn reload_events(log: &str) -> Vec<Reload> {
    log.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
        .filter_map(
            |v| match v.get("event").and_then(serde_json::Value::as_str) {
                Some("reload") => Some(Reload::Done),
                Some("reload_failed") => Some(Reload::Failed(
                    v.get("error")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("no reason given")
                        .to_owned(),
                )),
                _ => None,
            },
        )
        .collect()
}

#[cfg(test)]
pub(crate) mod tests;

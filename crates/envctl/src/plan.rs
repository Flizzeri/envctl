//! `envctl plan`: work out the desired environment, compare it with what
//! was last applied, print the changes by cost, and save the plan. See
//! "`envctl plan <name>`" in `docs/cli.md`.

use crate::cli::PlanArgs;
use crate::desired::{AccessName, Applied, DMount, Desired, GroupWrite, KindName, ToCreate};
use crate::diff::{self, Change, Cost};
use crate::envfile::Target;
use crate::guard::missing_containers;
use crate::machine::unreachable;
use crate::preflight::preflight;
use crate::redacted;
use crate::report::{ErrorItem, WarningItem, write_errors};
use crate::run::{Checked, Context, check_target};
use crate::sshcfg::{self, IncludeCheck};
use crate::store;
use envctl_config::{Engine, FileKind, HostFs, Name};
use serde::Serialize;
use std::io::{self, Write};

/// The version of the JSON document.
pub const SCHEMA: u32 = 1;

/// A credential location a `sensitive` mount covers, with the mount.
#[derive(Debug, Serialize)]
pub struct CredentialItem {
    /// Where the mount appears in the container.
    pub at: String,
    /// The mount's host path, as written.
    pub host: String,
    /// The credential location covered.
    pub location: String,
}

/// What `plan` found, as data. This is the `--json` document.
#[derive(Debug, Serialize)]
pub struct PlanReport {
    pub schema: u32,
    pub ok: bool,
    pub errors: Vec<ErrorItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub changes: Vec<Change>,
    pub nothing_to_change: bool,
    /// An earlier saved plan was deleted, because there is nothing to apply.
    pub removed_stale_plan: bool,
    pub credentials: Vec<CredentialItem>,
    pub mounts: Vec<DMount>,
    pub to_create: Vec<ToCreate>,
    /// The host folders `apply` will make group-writable.
    pub group_write: Vec<String>,
    pub http_rules: Vec<String>,
    pub warnings: Vec<WarningItem>,
    pub include_missing: bool,
    /// The line to add to `~/.ssh/config`, when it is missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_line: Option<String>,
    pub toolchains_ignored: Vec<String>,
    /// Where the plan was saved; null when nothing was saved.
    pub saved: Option<String>,
}

impl PlanReport {
    /// A restart change for each of these containers, which the engine does
    /// not have though the environment was applied: `apply` makes them again.
    pub(crate) fn add_missing_containers(&mut self, missing: &[String]) {
        for name in missing {
            self.changes.push(Change {
                cost: Cost::Restart,
                kind: "container_missing",
                at: Some(name.clone()),
                before: None,
                after: None,
            });
        }
        self.nothing_to_change = self.changes.is_empty();
    }

    /// When nothing else changed but the environment file's text differs
    /// from the record's, one live change: `apply` records the new text.
    pub(crate) fn add_text_change(&mut self, applied: Option<&Applied>, text: &str) {
        if self.changes.is_empty() && applied.is_some_and(|a| a.source != text) {
            self.changes.push(Change {
                cost: Cost::Live,
                kind: "file_text_changed",
                at: None,
                before: None,
                after: None,
            });
            self.nothing_to_change = false;
        }
    }
    fn refused(errors: Vec<ErrorItem>) -> Self {
        Self {
            schema: SCHEMA,
            ok: false,
            errors,
            name: None,
            changes: vec![],
            nothing_to_change: false,
            removed_stale_plan: false,
            credentials: vec![],
            mounts: vec![],
            to_create: vec![],
            group_write: vec![],
            http_rules: vec![],
            warnings: vec![],
            include_missing: false,
            include_line: None,
            toolchains_ignored: vec![],
            saved: None,
        }
    }
}

/// `envctl plan <name>`: the exit code, or the failure to write the output.
pub fn run(
    args: &PlanArgs,
    ctx: &Context<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<u8> {
    let report = build(&args.name, ctx).unwrap_or_else(PlanReport::refused);
    if args.json {
        serde_json::to_writer(&mut *out, &report).map_err(io::Error::from)?;
        writeln!(out)?;
    } else {
        report.write_text(out, err)?;
    }
    Ok(u8::from(!report.ok))
}

fn refused(path: &str, e: impl std::fmt::Display) -> Vec<ErrorItem> {
    vec![ErrorItem::refused(path, e)]
}

/// Every mount at `<rw folder>/.claude`: envctl mounts that path itself.
fn claude_conflicts(desired: &Desired) -> Vec<ErrorItem> {
    let claude_paths: Vec<String> = desired
        .workspace
        .mounts
        .iter()
        .filter_map(|m| match m {
            DMount::Bind {
                at,
                access: AccessName::Rw,
                kind: KindName::Directory,
                ..
            } => Some(format!("{}/.claude", at.trim_end_matches('/'))),
            _ => None,
        })
        .collect();
    desired
        .workspace
        .mounts
        .iter()
        .filter(|m| claude_paths.iter().any(|p| p == m.at()))
        .map(|m| {
            ErrorItem::refused(
                &format!("mount at {}", m.at()),
                format!(
                    "the mount at `{}` is refused: envctl mounts that path itself, read-only, so the agent cannot change the project's settings",
                    m.at()
                ),
            )
        })
        .collect()
}

/// An environment name from the command line, or the refusal.
pub(crate) fn parse_name(name_arg: &str) -> Result<Name, Vec<ErrorItem>> {
    // Only names: a path has no meaning to `apply`, which uses the saved plan.
    Name::new(name_arg).map_err(|e| {
        refused(
            "environment",
            format!("environment name `{name_arg}` is refused: {e}"),
        )
    })
}

/// What `plan` works out from the files and the engine, before it touches
/// the state folder. `apply` works it out again from scratch, with this.
pub(crate) struct Computed {
    pub checked: Checked,
    pub desired: Desired,
    /// Warnings of redaction: names shown but never assigned.
    redaction_warnings: Vec<WarningItem>,
}

/// Validation, the Docker refusal, `.claude` conflicts, redaction, the
/// engine's preflight and, on macOS, the machine and what it can reach.
/// Nothing is written.
pub(crate) fn compute(name: &Name, ctx: &Context<'_>) -> Result<Computed, Vec<ErrorItem>> {
    let checked = check_target(&Target::Name(name.clone()), ctx)?;
    if checked.env.engine == Engine::Docker {
        return Err(refused(
            "engine",
            "`engine = \"docker\"` is refused: phase 1 supports rootless Podman only, and Docker comes in phase 5",
        ));
    }
    let mut desired = Desired::build(&checked.env, &checked.validated);

    let conflicts = claude_conflicts(&desired);
    if !conflicts.is_empty() {
        return Err(conflicts);
    }
    // A redacted file that cannot be read with certainty refuses the plan.
    let redaction_warnings = redacted::check(&desired.workspace.mounts)?;
    // Only now is the engine asked, and nothing is written before it answers.
    preflight(ctx.runner).map_err(|e| refused("podman", e))?;
    if let Some(machine) = &checked.machine {
        let machine = machine.as_ref().map_err(|e| refused("podman machine", e))?;
        let outside = unreachable(machine, &desired, &checked.dirs.state);
        if !outside.is_empty() {
            return Err(outside
                .iter()
                .map(|(path, e)| ErrorItem::refused(path, e))
                .collect());
        }
    }
    desired.group_write = lacking_group_write(ctx.fs, &desired).map_err(|e| vec![e])?;
    Ok(Computed {
        checked,
        desired,
        redaction_warnings,
    })
}

/// Each `rw` folder mount whose resolved host folder has no group write: the
/// folders `apply` will change. A path that is not a folder is refused here,
/// where it can still be said before anything is approved.
fn lacking_group_write(fs: &dyn HostFs, desired: &Desired) -> Result<Vec<GroupWrite>, ErrorItem> {
    const GROUP_WRITE: u32 = 0o020;
    let mut found = Vec::new();
    for mount in &desired.workspace.mounts {
        let DMount::Bind {
            at,
            access: AccessName::Rw,
            resolved,
            kind: KindName::Directory,
            ..
        } = mount
        else {
            continue;
        };
        let meta = fs
            .symlink_metadata(std::path::Path::new(resolved))
            .map_err(|e| {
                ErrorItem::refused(
                    &format!("mount at {at}"),
                    format!("cannot read the mode of `{resolved}`: {e}; refused, because plan cannot tell whether it needs group write"),
                )
            })?;
        if meta.kind != FileKind::Directory {
            return Err(ErrorItem::refused(
                &format!("mount at {at}"),
                format!(
                    "`{resolved}` is {}, not a folder, so it cannot be mounted read-write as one; refused",
                    meta.kind
                ),
            ));
        }
        if meta.mode & GROUP_WRITE == 0 {
            found.push(GroupWrite {
                at: at.clone(),
                path: resolved.clone(),
            });
        }
    }
    Ok(found)
}

impl Computed {
    /// The report for this plan against what was applied. Nothing is saved
    /// yet: `saved` and `removed_stale_plan` are for the caller to set.
    pub(crate) fn report(&self, applied: Option<&Desired>) -> PlanReport {
        let Self {
            checked,
            desired,
            redaction_warnings,
        } = self;
        let mut changes = diff::changes(applied, desired);
        changes.extend(diff::group_write_changes(desired));
        let mut warnings: Vec<WarningItem> = checked
            .validated
            .warnings
            .iter()
            .map(WarningItem::from)
            .collect();
        warnings.extend(redaction_warnings.iter().cloned());
        let ssh_config = checked.dirs.state.join("ssh_config");
        let (include_missing, include_line) = match sshcfg::check(&checked.dirs.home, &ssh_config) {
            IncludeCheck::Present => (false, None),
            IncludeCheck::Missing => (
                true,
                Some(sshcfg::include_line(&checked.dirs.home, &ssh_config)),
            ),
            IncludeCheck::Unknown(reason) => {
                warnings.push(WarningItem {
                    path: "ssh_config".into(),
                    message: format!(
                        "the `Include` line in ~/.ssh/config could not be checked: {reason}"
                    ),
                });
                (false, None)
            }
        };
        let credentials = desired
            .workspace
            .mounts
            .iter()
            .filter_map(|m| match m {
                DMount::Bind {
                    at,
                    host,
                    credentials,
                    ..
                } => Some(credentials.iter().map(|c| CredentialItem {
                    at: at.clone(),
                    host: host.clone(),
                    location: c.clone(),
                })),
                _ => None,
            })
            .flatten()
            .collect();
        let http_rules = desired
            .proxy
            .allow
            .iter()
            .filter(|r| r.starts_with("http://"))
            .cloned()
            .collect();
        PlanReport {
            schema: SCHEMA,
            ok: true,
            errors: vec![],
            name: Some(desired.name.clone()),
            nothing_to_change: changes.is_empty(),
            removed_stale_plan: false,
            changes,
            credentials,
            mounts: desired.workspace.mounts.clone(),
            to_create: desired.to_create.clone(),
            group_write: desired.group_write.iter().map(|g| g.path.clone()).collect(),
            http_rules,
            warnings,
            include_missing,
            include_line,
            toolchains_ignored: checked
                .env
                .toolchains
                .iter()
                .map(|t| format!("{}@{}", t.name(), t.version()))
                .collect(),
            saved: None,
        }
    }
}

/// Work out the plan and save it, or say what was refused.
fn build(name_arg: &str, ctx: &Context<'_>) -> Result<PlanReport, Vec<ErrorItem>> {
    let name = parse_name(name_arg)?;
    let computed = compute(&name, ctx)?;
    let name = name.as_str();

    let store = store::open(&computed.checked.dirs.state, name, ctx.uid)
        .map_err(|e| refused("state", e))?;
    let applied = store
        .read_applied(name)
        .map_err(|e| refused("applied.json", e))?;
    let mut report = computed.report(applied.as_ref().map(|a| &a.desired));
    if applied.is_some() {
        let missing = missing_containers(ctx.runner, name).map_err(|e| refused("podman", e))?;
        report.add_missing_containers(&missing);
        report.add_text_change(applied.as_ref(), &computed.checked.source);
    }
    if report.changes.is_empty() {
        report.removed_stale_plan = store.delete_plan().map_err(|e| refused("plan.json", e))?;
    } else {
        let path = store
            .save_plan(&Applied {
                desired: computed.desired.clone(),
                source: computed.checked.source.clone(),
            })
            .map_err(|e| refused("plan.json", e))?;
        report.saved = Some(path.display().to_string());
    }
    Ok(report)
}

fn group_title(cost: Cost) -> &'static str {
    match cost {
        Cost::Create => "create:",
        Cost::Live => "live (no interruption):",
        Cost::Restart => "restart (the workspace is recreated):",
        Cost::Rebuild => "rebuild (the image is rebuilt):",
    }
}

pub(crate) fn change_line(c: &Change) -> String {
    let at = c.at.as_deref().unwrap_or("");
    let before = c.before.as_deref().unwrap_or("");
    let after = c.after.as_deref().unwrap_or("");
    match c.kind {
        "create_environment" => "the environment is not applied yet: all of it is new".into(),
        "allow_added" => format!("+ allow {after}"),
        "allow_removed" => format!("- allow {before}"),
        "allow_reordered" => "the allow-list's order changed".into(),
        "ssh_changed" => format!("ssh entry {before} -> {after}"),
        "ssh_kex_changed" => format!("ssh kex {before} -> {after}"),
        "mount_added" => format!("+ mount at {at}: {after}"),
        "mount_removed" => format!("- mount at {at}: {before}"),
        "mount_changed" => format!("~ mount at {at}:\n      was: {before}\n      now: {after}"),
        "mounts_reordered" => "the mounts' order changed".into(),
        "mount_point_missing" => format!("mount point to create: {at}"),
        "group_write" => format!("group write is added to the host folder {after}, mounted at {at}"),
        "image_changed" => format!("image {before} -> {after}"),
        "file_text_changed" => "the environment file's text changed, but nothing it describes did; apply records the new text".into(),
        "container_missing" => format!("container {at} is missing: it will be created again"),
        other => other.to_owned(),
    }
}

impl PlanReport {
    /// For a person: errors on `err`; everything else on `out`.
    pub(crate) fn write_text(&self, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<()> {
        write_errors(&self.errors, err)?;
        if !self.ok {
            return Ok(());
        }
        let name = self.name.as_deref().unwrap_or("");

        if !self.credentials.is_empty() {
            writeln!(out, "Credential locations covered by `sensitive` mounts:")?;
            for c in &self.credentials {
                writeln!(out, "  {}  (mount {} at {})", c.location, c.host, c.at)?;
            }
            writeln!(out)?;
        }

        if self.nothing_to_change {
            writeln!(out, "Environment `{name}`: nothing to change")?;
        } else {
            writeln!(out, "Changes to environment `{name}`:")?;
            for cost in [Cost::Create, Cost::Live, Cost::Restart, Cost::Rebuild] {
                let group: Vec<_> = self.changes.iter().filter(|c| c.cost == cost).collect();
                if group.is_empty() {
                    continue;
                }
                writeln!(out, "  {}", group_title(cost))?;
                for c in group {
                    writeln!(out, "    {}", change_line(c))?;
                }
            }
        }

        let binds: Vec<_> = self
            .mounts
            .iter()
            .filter_map(|m| match m {
                DMount::Bind {
                    at,
                    access,
                    host,
                    resolved,
                    ..
                } => Some((at, access, host, resolved)),
                _ => None,
            })
            .collect();
        if !binds.is_empty() {
            writeln!(out, "\nBind mounts:")?;
            for (at, access, host, resolved) in binds {
                let access = match access {
                    AccessName::Ro => "ro",
                    AccessName::Rw => "rw",
                };
                writeln!(out, "  {host} -> {resolved} ({access}) at {at}")?;
            }
        }

        if !self.to_create.is_empty() {
            writeln!(out, "\nHost folders and files `apply` will create:")?;
            for t in &self.to_create {
                writeln!(out, "  {} ({})", t.path, t.kind.word())?;
            }
        }

        if !self.group_write.is_empty() {
            writeln!(out, "\nHost folders that `apply` will make group-writable:")?;
            for path in &self.group_write {
                writeln!(out, "  {path}")?;
            }
        }

        if !self.http_rules.is_empty() {
            writeln!(out, "\nPlain-HTTP rules:")?;
            for r in &self.http_rules {
                writeln!(
                    out,
                    "  {r}: downloads through it have no integrity protection"
                )?;
            }
        }

        if !self.warnings.is_empty() || !self.toolchains_ignored.is_empty() {
            writeln!(out)?;
        }
        for w in &self.warnings {
            writeln!(out, "warning: {}: {}", w.path, w.message)?;
        }
        if !self.toolchains_ignored.is_empty() {
            writeln!(
                out,
                "note: toolchains are not installed until phase 3; ignored: {}",
                self.toolchains_ignored.join(", ")
            )?;
        }

        if let Some(line) = &self.include_line {
            writeln!(
                out,
                "\nTo connect with `ssh envctl-{name}`, add this line to ~/.ssh/config, before any Host or Match line:\n  {line}"
            )?;
        }

        match &self.saved {
            Some(path) => writeln!(out, "\nPlan saved to {path}")?,
            None if self.removed_stale_plan => {
                writeln!(out, "\nRemoved the saved plan; there is nothing to apply.")?;
            }
            None => writeln!(out, "\nNo plan saved.")?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::desired::{Applied, Desired};
    use crate::testutil::{
        GOOD, INFO, Machine, NO_ENGINE, Ran, Reply, Script, go, go_on, info_json, machine,
    };
    use envctl_config::Platform;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    /// A rootless Podman 5 where both containers of `proj` exist.
    fn present() -> Script {
        Script::podman_ok().on(&["container", "exists"], Reply::Says(String::new()))
    }

    fn plan(m: &Machine, extra: &[&str]) -> Ran {
        plan_with(m, &present(), extra)
    }

    fn plan_with(m: &Machine, script: &Script, extra: &[&str]) -> Ran {
        let mut args = vec!["plan", "proj"];
        args.extend_from_slice(extra);
        go(m, script, &args)
    }

    fn env_dir(m: &Machine) -> PathBuf {
        m.home.join(".local/state/envctl/proj")
    }

    fn mode(p: &std::path::Path) -> u32 {
        std::fs::metadata(p).unwrap().mode() & 0o7777
    }

    fn saved_plan(m: &Machine) -> Applied {
        serde_json::from_slice(&std::fs::read(env_dir(m).join("plan.json")).unwrap()).unwrap()
    }

    fn saved(m: &Machine) -> Desired {
        saved_plan(m).desired
    }

    /// Record what the last plan said as applied (changed by `edit`), and
    /// remove the plan. The record keeps the file text the plan saw.
    fn apply_by_hand(m: &Machine, edit: impl FnOnce(&mut Desired)) {
        let mut record = saved_plan(m);
        edit(&mut record.desired);
        let applied = env_dir(m).join("applied.json");
        std::fs::write(&applied, serde_json::to_vec(&record).unwrap()).unwrap();
        std::fs::set_permissions(&applied, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(env_dir(m).join("plan.json")).unwrap();
    }

    fn json(r: &Ran) -> serde_json::Value {
        serde_json::from_str(&r.out).unwrap_or_else(|e| panic!("{e}: {}", r.out))
    }

    fn kinds(v: &serde_json::Value) -> Vec<(String, String)> {
        v["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["cost"].as_str().unwrap().to_owned(),
                    c["kind"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    fn k(cost: &str, kind: &str) -> (String, String) {
        (cost.to_owned(), kind.to_owned())
    }

    // ---- first plan ----

    #[test]
    fn a_first_plan_creates_everything_and_saves_it() {
        let m = machine("proj.toml", GOOD);
        let r = plan(&m, &[]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(r.err, "");
        assert!(r.out.contains("create"), "{}", r.out);
        let path = env_dir(&m).join("plan.json");
        assert!(r.out.contains(&path.display().to_string()), "{}", r.out);
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&env_dir(&m)), 0o700);
        assert_eq!(mode(&m.home.join(".local/state/envctl")), 0o700);
    }

    #[test]
    fn the_saved_plan_is_the_desired_environment_with_resolved_paths() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        let d = saved(&m);
        let code = m.home.join("code").display().to_string();
        assert_eq!(d.name, "proj");
        assert_eq!(d.proxy.allow, ["registry.npmjs.org"]);
        assert_eq!(d.workspace.image, "localhost/envctl-workspace:dev");
        assert_eq!(d.ssh.alias, "envctl-proj");
        let v = serde_json::to_value(&d).unwrap();
        let mounts = &v["workspace"]["mounts"];
        assert_eq!(mounts[0]["type"], "bind");
        assert_eq!(mounts[0]["host"], "~/code");
        assert_eq!(mounts[0]["resolved"], code);
        assert_eq!(mounts[0]["access"], "rw");
        assert_eq!(mounts[1]["type"], "hidden");
        assert_eq!(mounts[1]["host"], format!("{code}/secrets"));
        assert_eq!(mounts[2]["type"], "volume");
    }

    #[test]
    fn json_output_has_the_documented_fields() {
        let m = machine("proj.toml", GOOD);
        let r = plan(&m, &["--json"]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(r.err, "");
        let v = json(&r);
        assert_eq!(v["schema"], 1);
        assert_eq!(v["ok"], true);
        assert_eq!(kinds(&v), [k("create", "create_environment")]);
        for key in [
            "errors",
            "credentials",
            "to_create",
            "http_rules",
            "warnings",
            "toolchains_ignored",
        ] {
            assert!(v[key].is_array(), "{key}");
        }
        assert_eq!(v["include_missing"], true);
        assert_eq!(
            v["saved"],
            env_dir(&m).join("plan.json").display().to_string()
        );
        assert_eq!(v["mounts"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn the_saved_plan_carries_the_kex_setting_for_the_ssh_entry() {
        let text = format!("{GOOD}\n[ssh]\nkex = \"pq-preferred\"\n");
        let m = machine("proj.toml", &text);
        let r = plan(&m, &[]);
        assert_eq!(r.code, 0, "{}", r.err);
        let v = serde_json::to_value(saved(&m)).unwrap();
        assert_eq!(v["ssh"]["kex"], "pq-preferred");

        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        let v = serde_json::to_value(saved(&m)).unwrap();
        assert_eq!(v["ssh"]["kex"], "pq-only");
    }

    // ---- costs ----

    #[test]
    fn an_allow_list_difference_is_live() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |d| d.proxy.allow.push("old.example.com".into()));
        let r = plan(&m, &["--json"]);
        assert_eq!(r.code, 0, "{}", r.err);
        let v = json(&r);
        assert_eq!(kinds(&v), [k("live", "allow_removed")]);
        assert_eq!(v["changes"][0]["before"], "old.example.com");

        edit_applied(&m, |d| d.proxy.allow.clear());
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(kinds(&v), [k("live", "allow_added")]);
        assert_eq!(v["changes"][0]["after"], "registry.npmjs.org");
    }

    /// Change the applied record in place.
    fn edit_applied(m: &Machine, edit: impl FnOnce(&mut Desired)) {
        let applied = env_dir(m).join("applied.json");
        let mut record: Applied =
            serde_json::from_slice(&std::fs::read(&applied).unwrap()).unwrap();
        edit(&mut record.desired);
        std::fs::write(&applied, serde_json::to_vec(&record).unwrap()).unwrap();
    }

    #[test]
    fn mount_differences_are_restart() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |d| {
            d.workspace.mounts.pop();
        });
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(kinds(&v), [k("restart", "mount_added")]);
        assert_eq!(v["changes"][0]["at"], "/home/agent/.cache");
    }

    #[test]
    fn a_moved_resolved_path_is_restart_and_shows_both_paths() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |d| {
            let mut v = serde_json::to_value(&*d).unwrap();
            v["workspace"]["mounts"][0]["resolved"] = "/old/place/code".into();
            *d = serde_json::from_value(v).unwrap();
        });
        let r = plan(&m, &[]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(r.out.contains("/old/place/code"), "{}", r.out);
        assert!(r.out.contains(&m.home.join("code").display().to_string()));
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(kinds(&v), [k("restart", "mount_changed")]);
    }

    // ---- group write on rw folders ----

    fn set_mode(p: &Path, mode: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    const HOST_FOLDERS: &str = "Host folders that `apply` will make group-writable:";

    #[test]
    fn a_rw_folder_without_group_write_is_listed_and_one_with_it_is_not() {
        let m = machine("proj.toml", GOOD);
        let code = m.home.join("code");
        let path = code.display().to_string();

        set_mode(&code, 0o755);
        let r = plan(&m, &[]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(r.out.contains(HOST_FOLDERS), "{}", r.out);
        let section = r.out.split(HOST_FOLDERS).nth(1).unwrap();
        assert!(section.trim_start().starts_with(&path), "{}", r.out);
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["group_write"], serde_json::json!([path]));
        // The change: live, at the mount, after the resolved path.
        let gw: Vec<_> = v["changes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["kind"] == "group_write")
            .collect();
        assert_eq!(gw.len(), 1, "{v}");
        assert_eq!(gw[0]["cost"], "live");
        assert_eq!(gw[0]["at"], "/work");
        assert_eq!(gw[0]["after"], path.as_str());
        // It is in the saved plan, which is what `apply` goes by.
        let saved = serde_json::to_value(saved(&m)).unwrap();
        assert_eq!(
            saved["group_write"],
            serde_json::json!([{ "at": "/work", "path": path }])
        );

        set_mode(&code, 0o775);
        let r = plan(&m, &[]);
        assert!(!r.out.contains(HOST_FOLDERS), "{}", r.out);
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["group_write"], serde_json::json!([]));
        assert!(
            !kinds(&v).iter().any(|(_, kind)| kind == "group_write"),
            "{v}"
        );
    }

    #[test]
    fn the_group_write_change_is_live_after_an_apply_too() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |_| {});
        set_mode(&m.home.join("code"), 0o755);
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(kinds(&v), [k("live", "group_write")]);
        assert_eq!(v["nothing_to_change"], false);
        let r = plan(&m, &[]);
        assert!(r.out.contains("live"), "{}", r.out);
        assert!(r.out.contains(HOST_FOLDERS), "{}", r.out);
    }

    #[test]
    fn a_folder_without_group_write_that_is_not_rw_or_not_a_folder_is_never_listed() {
        let text = "envctl = 1\nname = \"proj\"\nmounts = [\n  { host = \"~/ref\", at = \"/mnt/ref\", mode = \"ro\" },\n  { host = \"~/cfg/app.conf\", at = \"/mnt/app.conf\", mode = \"rw\" },\n]\n";
        let m = machine("proj.toml", text);
        std::fs::create_dir_all(m.home.join("ref")).unwrap();
        std::fs::create_dir_all(m.home.join("cfg")).unwrap();
        std::fs::write(m.home.join("cfg/app.conf"), "x").unwrap();
        set_mode(&m.home.join("ref"), 0o755);
        set_mode(&m.home.join("cfg/app.conf"), 0o644);
        let r = plan(&m, &[]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(!r.out.contains(HOST_FOLDERS), "{}", r.out);
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["group_write"], serde_json::json!([]));
        assert_eq!(kinds(&v), [k("create", "create_environment")]);
    }

    #[test]
    fn the_resolved_path_is_the_one_listed_not_the_one_written() {
        let m = machine("proj.toml", GOOD);
        let real = m.home.join("real");
        std::fs::create_dir_all(real.join("secrets")).unwrap();
        set_mode(&real, 0o755);
        std::fs::remove_dir_all(m.home.join("code")).unwrap();
        std::os::unix::fs::symlink(&real, m.home.join("code")).unwrap();
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(
            v["group_write"],
            serde_json::json!([real.display().to_string()])
        );
    }

    #[test]
    fn a_different_image_is_a_rebuild() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |d| {
            d.workspace.image = "localhost/envctl-workspace:old".into()
        });
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(kinds(&v), [k("rebuild", "image_changed")]);
    }

    #[test]
    fn several_costs_are_grouped_live_then_restart_then_rebuild() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |d| {
            d.workspace.image = "old".into();
            d.workspace.mounts.pop();
            d.proxy.allow.push("old.example.com".into());
        });
        let r = plan(&m, &[]);
        let live = r.out.find("live").expect("live group");
        let restart = r.out.find("restart").expect("restart group");
        let rebuild = r.out.find("rebuild").expect("rebuild group");
        assert!(live < restart && restart < rebuild, "{}", r.out);
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(
            kinds(&v),
            [
                k("live", "allow_removed"),
                k("restart", "mount_added"),
                k("rebuild", "image_changed")
            ]
        );
    }

    #[test]
    fn empty_groups_are_left_out() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |d| d.proxy.allow.push("old.example.com".into()));
        let r = plan(&m, &[]);
        assert!(r.out.contains("live"), "{}", r.out);
        assert!(
            !r.out.contains("restart") && !r.out.contains("rebuild"),
            "{}",
            r.out
        );
    }

    // ---- no change ----

    #[test]
    fn nothing_to_change_saves_nothing_and_deletes_a_stale_plan() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |_| {});
        let stale = env_dir(&m).join("plan.json");
        std::fs::write(&stale, "stale").unwrap();
        let r = plan(&m, &[]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(r.out.contains("nothing to change"), "{}", r.out);
        assert!(
            r.out
                .contains("Removed the saved plan; there is nothing to apply"),
            "{}",
            r.out
        );
        assert!(!stale.exists());

        // The second time there is no stale plan to remove.
        let r = plan(&m, &[]);
        assert!(!r.out.contains("Removed"), "{}", r.out);
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["nothing_to_change"], true);
        assert_eq!(v["removed_stale_plan"], false);
        assert_eq!(v["saved"], serde_json::Value::Null);
        assert_eq!(v["changes"], serde_json::json!([]));
    }

    #[test]
    fn json_says_when_a_stale_plan_was_removed() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |_| {});
        std::fs::write(env_dir(&m).join("plan.json"), "stale").unwrap();
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["removed_stale_plan"], true);
        assert!(!env_dir(&m).join("plan.json").exists());
    }

    #[test]
    fn a_plan_with_changes_does_not_report_a_removed_plan() {
        let m = machine("proj.toml", GOOD);
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["removed_stale_plan"], false);
    }

    #[test]
    fn a_missing_mount_point_is_a_restart_change_until_it_exists() {
        let text = "envctl = 1\nname = \"proj\"\nmounts = [\n  { host = \"~/code\", at = \"/work\", mode = \"rw\" },\n  { at = \"/work/missing\", mode = \"volume\" },\n]\n";
        let m = machine("proj.toml", text);
        plan(&m, &[]);
        apply_by_hand(&m, |_| {});
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(kinds(&v), [k("restart", "mount_point_missing")]);
        let missing = m.home.join("code/missing").display().to_string();
        assert_eq!(v["changes"][0]["at"], missing);
        // Once it exists, the change is gone.
        std::fs::create_dir(m.home.join("code/missing")).unwrap();
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["nothing_to_change"], true);
    }

    // ---- a container removed by hand ----

    const PROXY_NAME: &str = "envctl-proj-proxy";
    const WS_NAME: &str = "envctl-proj-ws";

    /// Podman where only the containers in `there` exist.
    fn only(there: &[&str]) -> Script {
        let mut s = Script::podman_ok();
        for name in [PROXY_NAME, WS_NAME] {
            let reply = if there.contains(&name) {
                Reply::Says(String::new())
            } else {
                Reply::Fails(String::new())
            };
            s = s.on(&["container", "exists", name], reply);
        }
        s
    }

    fn applied_machine() -> Machine {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |_| {});
        m
    }

    #[test]
    fn a_missing_container_is_a_restart_change_naming_it() {
        let m = applied_machine();
        let s = only(&[PROXY_NAME]);
        let r = plan_with(&m, &s, &["--json"]);
        assert_eq!(r.code, 0, "{}", r.err);
        let v = json(&r);
        assert_eq!(kinds(&v), [k("restart", "container_missing")]);
        assert_eq!(v["changes"][0]["at"], WS_NAME);
        assert_eq!(v["nothing_to_change"], false);
        assert!(env_dir(&m).join("plan.json").exists(), "the plan is saved");
        // Asked after the preflight, proxy first.
        let lines = s.lines();
        let at = |l: &str| lines.iter().position(|c| c == l).unwrap();
        assert!(at("podman info --format json") < at("podman container exists envctl-proj-proxy"));
        assert!(
            at("podman container exists envctl-proj-proxy")
                < at("podman container exists envctl-proj-ws")
        );

        let v = json(&plan_with(&m, &only(&[WS_NAME]), &["--json"]));
        assert_eq!(kinds(&v), [k("restart", "container_missing")]);
        assert_eq!(v["changes"][0]["at"], PROXY_NAME);

        let v = json(&plan_with(&m, &only(&[]), &["--json"]));
        assert_eq!(
            kinds(&v),
            [
                k("restart", "container_missing"),
                k("restart", "container_missing")
            ]
        );
        assert_eq!(v["changes"][0]["at"], PROXY_NAME);
        assert_eq!(v["changes"][1]["at"], WS_NAME);
    }

    #[test]
    fn a_missing_container_is_said_in_the_text() {
        let m = applied_machine();
        let r = plan_with(&m, &only(&[PROXY_NAME]), &[]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(r.out.contains("restart"), "{}", r.out);
        assert!(r.out.contains(WS_NAME), "{}", r.out);
        assert!(r.out.contains("missing"), "{}", r.out);
    }

    #[test]
    fn containers_that_exist_change_nothing_and_a_first_plan_does_not_ask() {
        let m = applied_machine();
        let v = json(&plan_with(&m, &only(&[PROXY_NAME, WS_NAME]), &["--json"]));
        assert_eq!(v["nothing_to_change"], true);

        let m = machine("proj.toml", GOOD);
        let s = Script::podman_ok();
        let r = plan_with(&m, &s, &["--json"]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(
            s.commands().iter().all(|c| c[0] != "container"),
            "{:?}",
            s.commands()
        );
    }

    #[test]
    fn podman_not_answering_about_a_container_refuses_the_plan() {
        let m = applied_machine();
        let r = plan_with(&m, &Script::podman_ok(), &[]);
        assert_eq!(r.code, 1, "{}", r.out);
        assert!(r.err.contains("container exists"), "{}", r.err);
        assert!(!env_dir(&m).join("plan.json").exists());
    }

    // ---- refusals ----

    fn with_old_plan(m: &Machine) -> PathBuf {
        let dir = env_dir(m);
        std::fs::create_dir_all(&dir).unwrap();
        for d in [dir.parent().unwrap(), &dir] {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let p = dir.join("plan.json");
        std::fs::write(&p, "OLD").unwrap();
        p
    }

    #[test]
    fn a_parse_or_validation_error_saves_nothing_and_keeps_the_old_plan() {
        for text in [
            "envctl = 1\nname = \"proj\"\nbogus = 1\n",
            "envctl = 1\nname = \"proj\"\nmounts = [{ host = \"~\", at = \"/h\", mode = \"rw\" }]\n",
        ] {
            let m = machine("proj.toml", text);
            let old = with_old_plan(&m);
            let r = plan(&m, &[]);
            assert_eq!(r.code, 1, "{}", r.out);
            assert_eq!(r.out, "");
            assert!(!r.err.is_empty());
            assert_eq!(std::fs::read_to_string(&old).unwrap(), "OLD");
        }
    }

    const WITH_ENV: &str = r#"
envctl = 1
name = "proj"
mounts = [
  { host = "~/code", at = "/work", mode = "rw" },
  { at = "/work/.env", mode = "redacted", show = ["PORT", "GONE"] },
]
"#;

    fn with_env_file(content: &[u8]) -> Machine {
        let m = machine("proj.toml", WITH_ENV);
        std::fs::write(m.home.join("code/.env"), content).unwrap();
        m
    }

    #[test]
    fn a_redacted_file_that_cannot_be_read_refuses_the_plan_and_keeps_the_old_one() {
        let secret = "hunter2-distinct";
        for (content, line) in [
            (format!("A=1\nPORT=1\n{secret} oops\n"), "line 3"),
            (format!("A=\"{secret}\nB=1\n"), "line 1"),
        ] {
            let m = with_env_file(content.as_bytes());
            let old = with_old_plan(&m);
            let r = plan(&m, &[]);
            assert_eq!(r.code, 1, "{}", r.out);
            assert_eq!(r.out, "");
            assert!(r.err.contains("/work/.env"), "{}", r.err);
            assert!(
                r.err
                    .contains(&m.home.join("code/.env").display().to_string()),
                "{}",
                r.err
            );
            assert!(r.err.contains(line), "{}", r.err);
            assert!(!r.err.contains(secret), "{}", r.err);
            assert_eq!(std::fs::read_to_string(&old).unwrap(), "OLD");
            let j = plan(&m, &["--json"]);
            assert_eq!(json(&j)["ok"], false);
            assert!(!j.out.contains(secret), "{}", j.out);
            assert_eq!(std::fs::read_to_string(&old).unwrap(), "OLD");
        }
    }

    #[test]
    fn a_redacted_file_over_one_mebibyte_refuses_the_plan() {
        let m = with_env_file(&vec![b'#'; 1024 * 1024 + 1]);
        let r = plan(&m, &[]);
        assert_eq!(r.code, 1, "{}", r.out);
        assert!(r.err.contains("/work/.env"), "{}", r.err);
        assert!(!env_dir(&m).join("plan.json").exists());
    }

    #[test]
    fn a_good_redacted_file_plans_and_an_absent_shown_name_is_a_warning() {
        let m = with_env_file(b"# note\nPORT=1\nSECRET=x\n");
        let r = plan(&m, &[]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(env_dir(&m).join("plan.json").exists());
        assert!(
            r.out.contains("warning: mount at /work/.env:") && r.out.contains("`GONE`"),
            "{}",
            r.out
        );
        assert!(!r.out.contains("`PORT`"), "{}", r.out);
        let v = json(&plan(&m, &["--json"]));
        let w: Vec<_> = v["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["message"].as_str().unwrap().contains("`GONE`"))
            .collect();
        assert_eq!(w.len(), 1, "{v}");
        assert_eq!(w[0]["path"], "mount at /work/.env");
    }

    #[test]
    fn json_mode_reports_errors_in_the_document() {
        let m = machine("proj.toml", "envctl = 1\nname = \"proj\"\nbogus = 1\n");
        let r = plan(&m, &["--json"]);
        assert_eq!(r.code, 1);
        assert_eq!(r.err, "");
        let v = json(&r);
        assert_eq!(v["ok"], false);
        assert_eq!(v["errors"][0]["line"], 3);
        assert_eq!(v["saved"], serde_json::Value::Null);
    }

    #[test]
    fn docker_is_refused_saying_phase_five() {
        let m = machine(
            "proj.toml",
            "envctl = 1\nname = \"proj\"\nengine = \"docker\"\n",
        );
        let r = plan(&m, &[]);
        assert_eq!(r.code, 1);
        assert!(
            r.err.contains("Docker") && r.err.contains("phase 5"),
            "{}",
            r.err
        );
        assert!(!env_dir(&m).join("plan.json").exists());
    }

    // ---- the preflight ----

    fn refused_before_the_store(m: &Machine, r: &Ran, words: &[&str]) {
        assert_eq!(r.code, 1, "{}", r.out);
        assert_eq!(r.out, "");
        for w in words {
            assert!(r.err.contains(w), "{w}: {}", r.err);
        }
        assert!(!env_dir(m).exists(), "the store was opened");
    }

    #[test]
    fn plan_refuses_when_podman_does_not_answer_and_saves_nothing() {
        let m = machine("proj.toml", GOOD);
        let r = go(&m, &NO_ENGINE, &["plan", "proj"]);
        refused_before_the_store(&m, &r, &["podman info", "did not answer"]);
        let s = Script::new().on(INFO, Reply::Fails("no connection".into()));
        let r = go(&m, &s, &["plan", "proj"]);
        refused_before_the_store(&m, &r, &["no connection"]);
    }

    #[test]
    fn plan_refuses_unreadable_info_rootful_and_old_podman() {
        let m = machine("proj.toml", GOOD);
        for (info, words) in [
            ("not json".to_owned(), "cannot read the output"),
            (info_json(false, "5.8.11"), "not rootless"),
            (info_json(true, "4.9.3"), "older than 5.0"),
        ] {
            let s = Script::new().on(INFO, Reply::Says(info));
            let r = go(&m, &s, &["plan", "proj"]);
            refused_before_the_store(&m, &r, &[words]);
        }
    }

    #[test]
    fn a_refusal_by_the_preflight_is_in_the_json_and_leaves_an_old_plan_alone() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        let before = std::fs::read(env_dir(&m).join("plan.json")).unwrap();
        let s = Script::new().on(INFO, Reply::Says(info_json(false, "5.8.11")));
        let r = go(&m, &s, &["plan", "proj", "--json"]);
        assert_eq!(r.code, 1);
        let v = json(&r);
        assert_eq!(v["ok"], false);
        assert!(
            v["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains("not rootless")
        );
        assert_eq!(
            std::fs::read(env_dir(&m).join("plan.json")).unwrap(),
            before
        );
    }

    #[test]
    fn validate_does_not_run_the_preflight() {
        let m = machine("proj.toml", GOOD);
        let s = Script::new();
        let r = go(&m, &s, &["validate", "proj"]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(
            s.commands().iter().all(|c| c[0] != "info"),
            "{:?}",
            s.commands()
        );
    }

    #[test]
    fn the_preflight_runs_after_validation() {
        let m = machine("proj.toml", "envctl = 1\nname = \"proj\"\nbogus = 1\n");
        let s = Script::podman_ok();
        let r = go(&m, &s, &["plan", "proj"]);
        assert_eq!(r.code, 1);
        assert!(r.err.contains("bogus"), "{}", r.err);
        assert!(
            s.commands().iter().all(|c| c[0] != "info"),
            "{:?}",
            s.commands()
        );
    }

    // ---- the project's .claude ----

    const WITH_CLAUDE: &str = r#"
envctl = 1
name = "proj"
mounts = [
  { host = "~/code", at = "/work", mode = "rw" },
  { at = "/work/.claude", mode = "volume" },
]
"#;

    #[test]
    fn a_mount_at_the_projects_dot_claude_is_refused() {
        let m = machine("proj.toml", WITH_CLAUDE);
        let r = go(&m, &Script::podman_ok(), &["plan", "proj"]);
        assert_eq!(r.code, 1, "{}", r.out);
        assert!(r.err.contains("/work/.claude"), "{}", r.err);
        assert!(
            r.err.contains("envctl mounts that path itself"),
            "{}",
            r.err
        );
        assert!(!env_dir(&m).exists());
    }

    #[test]
    fn dot_claude_under_a_read_only_folder_or_elsewhere_is_allowed() {
        for text in [
            "envctl = 1\nname = \"proj\"\nmounts = [{ host = \"~/code\", at = \"/work\", mode = \"ro\" }, { at = \"/work/.claude\", mode = \"volume\" }]\n",
            "envctl = 1\nname = \"proj\"\nmounts = [{ host = \"~/code\", at = \"/work\", mode = \"rw\" }, { at = \"/home/agent/.claude\", mode = \"volume\" }]\n",
        ] {
            let m = machine("proj.toml", text);
            let r = plan(&m, &[]);
            assert_eq!(r.code, 0, "{text}: {}", r.err);
        }
    }

    // ---- the Podman machine, on macOS ----

    const LIST: &[&str] = &["system", "connection", "list", "--format", "json"];

    /// The default connection's machine, as the real one answers: inspect
    /// gives the socket and the config folder; the shared folders are in the
    /// config file, which is written under the home folder.
    fn mac_script(m: &Machine, shared: &[&Path], socket: &Path) -> Script {
        let mounts: Vec<String> = shared
            .iter()
            .map(|p| {
                format!(
                    r#"{{"OriginalInput":"","ReadOnly":false,"Source":"{}","Target":"{}","Type":"virtiofs"}}"#,
                    p.display(),
                    p.display()
                )
            })
            .collect();
        let dir = m.home.join("machine-config");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("envctl.json"),
            format!(r#"{{"Mounts":[{}],"Name":"envctl"}}"#, mounts.join(",")),
        )
        .unwrap();
        let inspect = format!(
            r#"[{{"ConfigDir":{{"Path":"{}"}},"ConnectionInfo":{{"PodmanSocket":{{"Path":"{}"}},"PodmanPipe":null}},"Name":"envctl","SSHConfig":{{"Port":49657}},"State":"running","UserModeNetworking":true,"Rootful":false,"Rosetta":false}}]"#,
            dir.display(),
            socket.display(),
        );
        let list = r#"[{"Name":"envctl","URI":"ssh://core@127.0.0.1:1/run/user/1/podman/podman.sock","IsMachine":true,"Default":true}]"#;
        Script::podman_ok()
            .on(LIST, Reply::Says(list.into()))
            .on(&["machine", "inspect", "envctl"], Reply::Says(inspect))
    }

    fn mac(m: &Machine, s: &Script, args: &[&str]) -> Ran {
        go_on(Platform::MacOs, m, s, args)
    }

    #[test]
    fn on_macos_a_plan_inside_the_shared_folders_is_saved() {
        let m = machine("proj.toml", GOOD);
        let s = mac_script(&m, &[&m.home], &m.home.join("api.sock"));
        let r = mac(&m, &s, &["plan", "proj"]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(env_dir(&m).join("plan.json").exists());
        // The socket came from the machine, so validation has nothing to warn of.
        assert!(!r.out.contains("inputs.engine_socket"), "{}", r.out);
    }

    #[test]
    fn on_macos_a_bind_mount_outside_the_shared_folders_is_refused_by_name() {
        let m = machine("proj.toml", GOOD);
        let shared = m.home.join(".local");
        let s = mac_script(&m, &[&shared], &m.home.join("api.sock"));
        let r = mac(&m, &s, &["plan", "proj"]);
        assert_eq!(r.code, 1, "{}", r.out);
        let code = m.home.join("code").display().to_string();
        assert!(
            r.err.contains("~/code") && r.err.contains("/work"),
            "{}",
            r.err
        );
        assert!(r.err.contains(&code), "{}", r.err);
        assert!(r.err.contains(&shared.display().to_string()), "{}", r.err);
        assert!(!env_dir(&m).join("plan.json").exists());
    }

    #[test]
    fn on_macos_a_state_folder_outside_the_shared_folders_is_refused() {
        let m = machine("proj.toml", GOOD);
        let shared = m.home.join("code");
        let s = mac_script(&m, &[&shared], &m.home.join("api.sock"));
        let r = mac(&m, &s, &["plan", "proj"]);
        assert_eq!(r.code, 1, "{}", r.out);
        assert!(r.err.contains("state folder"), "{}", r.err);
        assert!(r.err.contains("shared folders"), "{}", r.err);
        let state = m.home.join(".local/state/envctl").display().to_string();
        assert!(r.err.contains(&state), "{}", r.err);
        assert!(r.err.contains("podman machine init --volume"), "{}", r.err);
        assert!(r.err.contains("never"), "{}", r.err);
        assert!(!env_dir(&m).join("plan.json").exists());
    }

    #[test]
    fn on_macos_a_machine_that_shares_nothing_refuses_the_state_folder() {
        let m = machine("proj.toml", GOOD);
        let s = mac_script(&m, &[], &m.home.join("api.sock"));
        let r = mac(&m, &s, &["plan", "proj"]);
        assert_eq!(r.code, 1, "{}", r.out);
        assert!(r.err.contains("podman machine init --volume"), "{}", r.err);
        assert!(r.err.contains("none"), "{}", r.err);
        assert!(!env_dir(&m).exists());
    }

    #[test]
    fn on_macos_a_machine_that_cannot_be_read_stops_plan_but_only_warns_in_validate() {
        let m = machine("proj.toml", GOOD);
        let list = r#"[{"Name":"envctl","URI":"ssh://x","IsMachine":true,"Default":true}]"#;
        let s = Script::podman_ok()
            .on(LIST, Reply::Says(list.into()))
            .on(&["machine", "inspect"], Reply::Fails("no such vm".into()));
        let r = mac(&m, &s, &["plan", "proj"]);
        assert_eq!(r.code, 1, "{}", r.out);
        assert!(
            r.err.contains("Podman machine could not be read"),
            "{}",
            r.err
        );
        assert!(r.err.contains("no such vm"), "{}", r.err);
        assert!(!env_dir(&m).exists());
        let r = mac(&m, &s, &["validate", "proj"]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(r.out.contains("inputs.engine_socket"), "{}", r.out);
    }

    #[test]
    fn on_macos_the_machines_socket_is_what_validation_refuses_to_mount() {
        let socket = "envctl = 1\nname = \"proj\"\nmounts = [{ host = \"~/api.sock\", at = \"/s\", mode = \"ro\" }]\n";
        let m = machine("proj.toml", socket);
        std::fs::write(m.home.join("api.sock"), b"").unwrap();
        let s = mac_script(&m, &[&m.home], &m.home.join("api.sock"));
        let r = mac(&m, &s, &["validate", "proj"]);
        assert_eq!(r.code, 1, "{}", r.out);
        assert!(r.err.contains("socket"), "{}", r.err);
    }

    #[test]
    fn on_linux_no_machine_is_read() {
        let m = machine("proj.toml", GOOD);
        let s = Script::podman_ok();
        let r = go(&m, &s, &["plan", "proj"]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(
            s.commands().iter().all(|c| c[0] != "machine"),
            "{:?}",
            s.commands()
        );
    }

    #[test]
    fn a_bad_name_is_refused() {
        let m = machine("proj.toml", GOOD);
        for bad in ["Bad_Name", "../x", "proj.toml"] {
            let r = go(&m, &NO_ENGINE, &["plan", bad]);
            assert_eq!(r.code, 1, "{bad}");
            assert!(r.err.contains(bad), "{}", r.err);
        }
    }

    #[test]
    fn a_bad_applied_record_is_refused_and_the_old_plan_kept() {
        for bad in ["not json", "{\"schema\":2}", ""] {
            let m = machine("proj.toml", GOOD);
            let old = with_old_plan(&m);
            std::fs::write(env_dir(&m).join("applied.json"), bad).unwrap();
            let r = plan(&m, &[]);
            assert_eq!(r.code, 1, "{bad}");
            assert!(r.err.contains("applied.json"), "{}", r.err);
            assert_eq!(std::fs::read_to_string(&old).unwrap(), "OLD");
        }
    }

    #[test]
    fn a_record_without_source_is_refused_by_plan() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |_| {});
        let p = env_dir(&m).join("applied.json");
        let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("source");
        std::fs::write(&p, v.to_string()).unwrap();
        let r = plan(&m, &[]);
        assert_eq!(r.code, 1, "{}", r.out);
        assert!(r.err.contains("applied.json"), "{}", r.err);
        assert!(r.err.contains("envctl plan proj"), "{}", r.err);
        assert!(r.err.contains("envctl apply proj"), "{}", r.err);
        assert!(!env_dir(&m).join("plan.json").exists());
    }
    #[test]
    fn a_record_of_another_name_or_schema_is_refused() {
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |d| d.name = "other".into());
        let r = plan(&m, &[]);
        assert_eq!(r.code, 1);
        assert!(r.err.contains("other"), "{}", r.err);

        edit_applied(&m, |d| {
            d.name = "proj".into();
            d.schema = 7;
        });
        let r = plan(&m, &[]);
        assert_eq!(r.code, 1);
        assert!(r.err.contains("schema"), "{}", r.err);
    }

    #[test]
    fn an_unreadable_record_is_refused() {
        if crate::testutil::skip_as_root("an_unreadable_record_is_refused") {
            return;
        }
        let m = machine("proj.toml", GOOD);
        plan(&m, &[]);
        apply_by_hand(&m, |_| {});
        let p = env_dir(&m).join("applied.json");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        let r = plan(&m, &[]);
        assert_eq!(r.code, 1);
        assert!(r.err.contains("applied.json"), "{}", r.err);
    }

    #[test]
    fn a_held_lock_refuses() {
        let m = machine("proj.toml", GOOD);
        let uid = std::fs::metadata(&m.home).unwrap().uid();
        let _held = crate::store::open(&m.home.join(".local/state/envctl"), "proj", uid).unwrap();
        let r = plan(&m, &[]);
        assert_eq!(r.code, 1);
        assert!(r.err.contains("another envctl command is working on environment `proj`; try again when it finishes"), "{}", r.err);
        assert!(!env_dir(&m).join("plan.json").exists());
    }

    #[test]
    fn a_state_folder_others_can_write_is_refused() {
        let m = machine("proj.toml", GOOD);
        let state = m.home.join(".local/state/envctl");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o770)).unwrap();
        let r = plan(&m, &[]);
        assert_eq!(r.code, 1);
        assert!(r.err.contains("state folder"), "{}", r.err);
    }

    // ---- the Include line ----

    const INCLUDE: &str = "Include ~/.local/state/envctl/ssh_config";

    fn ssh_config(m: &Machine, text: &str) -> PathBuf {
        let dir = m.home.join(".ssh");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config");
        std::fs::write(&p, text).unwrap();
        p
    }

    #[test]
    fn a_missing_include_line_is_shown_exactly() {
        let m = machine("proj.toml", GOOD);
        let r = plan(&m, &[]);
        assert!(r.out.contains(INCLUDE), "{}", r.out);
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["include_missing"], true);
        assert_eq!(v["include_line"], INCLUDE);
        ssh_config(&m, "Host other\n  User x\n");
        assert!(plan(&m, &[]).out.contains(INCLUDE));
    }

    #[test]
    fn a_present_include_line_is_not_mentioned() {
        for text in [
            format!("{INCLUDE}\nHost x\n"),
            format!("include {}/.local/state/envctl/ssh_config\n", "HOME"),
        ] {
            let m = machine("proj.toml", GOOD);
            let text = text.replace("HOME", &m.home.display().to_string());
            ssh_config(&m, &text);
            let r = plan(&m, &[]);
            assert!(!r.out.contains("Include"), "{text}: {}", r.out);
            let v = json(&plan(&m, &["--json"]));
            assert_eq!(v["include_missing"], false);
        }
    }

    #[test]
    fn an_include_after_a_host_line_counts_as_missing() {
        let m = machine("proj.toml", GOOD);
        ssh_config(&m, &format!("Host x\n{INCLUDE}\n"));
        assert!(plan(&m, &[]).out.contains(INCLUDE));
    }

    #[test]
    fn an_unreadable_ssh_config_is_a_warning_not_an_error() {
        if crate::testutil::skip_as_root("an_unreadable_ssh_config_is_a_warning_not_an_error") {
            return;
        }
        let m = machine("proj.toml", GOOD);
        let p = ssh_config(&m, "Host x\n");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        let r = plan(&m, &[]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(r.out.contains("could not be checked"), "{}", r.out);
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["include_missing"], false);
        assert!(v["warnings"].as_array().unwrap().iter().any(|w| {
            w["message"]
                .as_str()
                .unwrap()
                .contains("could not be checked")
        }));
    }

    // ---- text ----

    #[test]
    fn credentials_come_first_and_name_their_mount() {
        let text = "envctl = 1\nname = \"proj\"\nmounts = [\n  { host = \"~/.aws\", at = \"/home/agent/.aws\", mode = \"ro\", sensitive = true },\n]\n";
        let m = machine("proj.toml", text);
        std::fs::create_dir_all(m.home.join(".aws")).unwrap();
        let r = plan(&m, &[]);
        assert_eq!(r.code, 0, "{}{}", r.out, r.err);
        let aws = m.home.join(".aws").display().to_string();
        let cred = r.out.find(&aws).expect("credential location named");
        assert!(r.out[..cred].contains("redential"), "{}", r.out);
        let create = r.out.find("create").unwrap();
        assert!(cred < create, "credentials before changes: {}", r.out);
        assert!(r.out.contains("/home/agent/.aws"), "{}", r.out);
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["credentials"][0]["at"], "/home/agent/.aws");
        assert_eq!(v["credentials"][0]["location"], aws);
        assert_eq!(v["credentials"][0]["host"], "~/.aws");
    }

    #[test]
    fn http_rules_carry_the_integrity_note() {
        let text = "envctl = 1\nname = \"proj\"\n[network]\nallow = [\"http://example.com\", \"registry.npmjs.org\"]\n";
        let m = machine("proj.toml", text);
        let r = plan(&m, &[]);
        assert!(r.out.contains("http://example.com"), "{}", r.out);
        assert!(
            r.out
                .contains("downloads through it have no integrity protection"),
            "{}",
            r.out
        );
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["http_rules"], serde_json::json!(["http://example.com"]));
    }

    #[test]
    fn toolchains_get_the_phase_three_note() {
        let text = "envctl = 1\nname = \"proj\"\ntoolchains = [\"node@22\"]\n";
        let m = machine("proj.toml", text);
        let r = plan(&m, &[]);
        assert!(
            r.out.contains("node@22") && r.out.contains("phase 3"),
            "{}",
            r.out
        );
        let v = json(&plan(&m, &["--json"]));
        assert_eq!(v["toolchains_ignored"], serde_json::json!(["node@22"]));
        // Not part of the desired environment.
        assert!(!serde_json::to_string(&saved(&m)).unwrap().contains("node"));
    }

    #[test]
    fn bind_mounts_and_mount_points_are_listed() {
        let text = "envctl = 1\nname = \"proj\"\nmounts = [\n  { host = \"~/code\", at = \"/work\", mode = \"rw\" },\n  { at = \"/work/missing\", mode = \"volume\" },\n]\n";
        let m = machine("proj.toml", text);
        let r = plan(&m, &[]);
        assert_eq!(r.code, 0, "{}{}", r.out, r.err);
        assert!(r.out.contains("~/code"), "{}", r.out);
        assert!(r.out.contains(&m.home.join("code").display().to_string()));
        assert!(r.out.contains("rw"), "{}", r.out);
    }
}

//! `envctl apply` against a fake engine (`Script`) and a temporary home.

use crate::commands::{self, ProjectClaude, WorkspaceInputs};
use crate::desired::{Applied, Desired, KexName};
use crate::sshentry::{render_ssh_config, ssh_entry};
use crate::testutil::{
    Go, INFO, Machine, Ran, Reply, Script, WithKeygen, go, info_json, machine, sample,
};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

pub(crate) const PODMAN: &str = "/usr/bin/podman";
const RELOAD: &str = r#"{"event":"reload","time_ms":1,"rules":2}"#;
const RELOAD_FAILED: &str =
    r#"{"event":"reload_failed","time_ms":1,"error":"policy.toml: allow[1]: \"bad\""}"#;

/// Every kind of change: a folder, a hidden folder, a redacted file, two
/// volumes (one with its mount point in the folder) and a file mounted
/// read-only inside the folder.
pub(crate) fn full(allow: &str, mounts: &str, ssh: &str) -> String {
    format!(
        r#"
envctl = 1
name = "proj"
mounts = [
  {{ host = "~/code", at = "/work", mode = "rw" }},
  {{ at = "/work/secrets", mode = "hidden" }},
  {{ at = "/work/.env", mode = "redacted", show = ["PORT"] }},
  {mounts}
  {{ host = "~/cfg/app.conf", at = "/work/app.conf", mode = "ro" }},
]
[network]
allow = [{allow}]
{ssh}
"#
    )
}

pub(crate) const VOLUMES: &str = r#"{ at = "/work/node_modules", mode = "volume" },
  { at = "/home/agent/.cache", mode = "volume" },"#;

pub(crate) fn full_default() -> String {
    full(r#""registry.npmjs.org""#, VOLUMES, "")
}

pub(crate) fn fixture_with(toml: &str) -> Machine {
    let m = machine("proj.toml", toml);
    std::fs::write(m.home.join("code/.env"), "PORT=8080\nSECRET=hunter2\n").unwrap();
    std::fs::create_dir_all(m.home.join("cfg")).unwrap();
    std::fs::write(m.home.join("cfg/app.conf"), "x").unwrap();
    m
}

pub(crate) fn fixture() -> Machine {
    fixture_with(&full_default())
}

pub(crate) fn state_dir(m: &Machine) -> PathBuf {
    m.home.join(".local/state/envctl")
}

pub(crate) fn env_dir(m: &Machine) -> PathBuf {
    state_dir(m).join("proj")
}

pub(crate) fn set_env(m: &Machine, toml: &str) {
    let path = m.home.join(".config/envctl/environments/proj.toml");
    std::fs::write(path, toml).unwrap();
}

pub(crate) fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().mode() & 0o7777
}

/// `plan`, with both containers there (they are only asked about once there
/// is a record).
pub(crate) fn plan(m: &Machine) -> Ran {
    plan_on(m, &engine(&[PROXY, WS], &[]))
}

pub(crate) fn plan_on(m: &Machine, script: &Script) -> Ran {
    let r = go(m, script, &["plan", "proj"]);
    assert_eq!(r.code, 0, "plan: {}", r.err);
    r
}

fn saved_plan(m: &Machine) -> Desired {
    let plan: Applied =
        serde_json::from_slice(&std::fs::read(env_dir(m).join("plan.json")).unwrap()).unwrap();
    plan.desired
}

pub(crate) fn applied_record(m: &Machine) -> Applied {
    serde_json::from_slice(&std::fs::read(env_dir(m).join("applied.json")).unwrap()).unwrap()
}

pub(crate) fn record(m: &Machine) -> Desired {
    applied_record(m).desired
}

pub(crate) const LABELS: &str = r#"{"envctl.env":"proj","envctl.managed":"1"}"#;

/// What `podman <kind> inspect` says of one of ours.
pub(crate) fn ours_json(kind: &str, running: bool) -> String {
    match kind {
        "network" => format!(r#"[{{"name":"n","labels":{LABELS}}}]"#),
        "volume" => format!(r#"[{{"Name":"n","Labels":{LABELS}}}]"#),
        "secret" => format!(r#"[{{"ID":"i","Spec":{{"Name":"n","Labels":{LABELS}}}}}]"#),
        _ => format!(
            r#"[{{"Name":"n","Config":{{"Labels":{LABELS}}},"State":{{"Running":{running}}}}}]"#
        ),
    }
}

/// What `podman <kind> inspect` says of something that is not ours.
pub(crate) fn foreign_json(kind: &str) -> String {
    match kind {
        "network" => r#"[{"name":"n","labels":{}}]"#.into(),
        "volume" => r#"[{"Name":"n","Labels":null}]"#.into(),
        "secret" => r#"[{"ID":"i","Spec":{"Name":"n"}}]"#.into(),
        _ => r#"[{"Name":"n","Config":{"Labels":{"other":"1"}},"State":{"Running":true}}]"#.into(),
    }
}

/// A Podman 5 where only `existing` (kind, name) is there, and ours, the
/// containers running. `extra` answers come first.
pub(crate) fn engine(existing: &[(&str, &str)], extra: &[(&[&str], Reply)]) -> Script {
    let mut s = Script::new();
    for (prefix, reply) in extra {
        s = s.on(prefix, reply.clone());
    }
    for (kind, name) in existing {
        s = s.on(&[kind, "exists", name], Reply::Says(String::new()));
        s = s.on(
            &[kind, "inspect", "--format", "json", name],
            Reply::Says(ours_json(kind, true)),
        );
    }
    for kind in ["network", "volume", "secret", "container"] {
        s = s.on(&[kind, "exists"], Reply::Fails(String::new()));
    }
    // A volume that is `agent`'s already: nothing to hand over.
    s.on(
        &["exec", "-u", "root", WS.1, "stat"],
        Reply::Says("1000\n".into()),
    )
    .on(INFO, Reply::Says(info_json(true, "5.8.11")))
    .on(&["image", "exists"], Reply::Says(String::new()))
    .on(
        &["logs"],
        Reply::seq(vec![Reply::Says(String::new()), Reply::Says(RELOAD.into())]),
    )
    .on::<&str>(&[], Reply::Says(String::new()))
}

pub(crate) const PROXY: (&str, &str) = ("container", "envctl-proj-proxy");
pub(crate) const WS: (&str, &str) = ("container", "envctl-proj-ws");

/// Everything a first apply of `full_default` makes.
pub(crate) const ALL: &[(&str, &str)] = &[
    ("network", "envctl-proj-int"),
    ("network", "envctl-proj-out"),
    ("volume", "envctl-proj-vol-1"),
    ("volume", "envctl-proj-vol-2"),
    ("volume", "envctl-proj-claude"),
    ("secret", "envctl-proj-hostkey"),
    ("secret", "envctl-proj-authkey"),
    PROXY,
    WS,
];

pub(crate) fn apply_args(m: &Machine, script: &Script, args: &[&str]) -> Ran {
    let keygen = WithKeygen(script);
    Go::new(m, &keygen).podman(PODMAN).run(args)
}

pub(crate) fn apply(m: &Machine, script: &Script) -> Ran {
    apply_args(m, script, &["apply", "proj", "--yes"])
}

/// A machine whose environment has been applied once.
pub(crate) fn applied() -> Machine {
    let m = fixture();
    plan(&m);
    let r = apply(&m, &engine(&[], &[]));
    assert_eq!(r.code, 0, "first apply: {}", r.err);
    m
}

pub(crate) fn read_only(line: &str) -> bool {
    let w: Vec<&str> = line.split(' ').collect();
    w[0] == "podman"
        && (matches!(w[1], "info" | "system" | "logs")
            || (w[1] == "image" && w[2] == "exists")
            || matches!(w.get(2), Some(&("exists" | "inspect"))))
}

pub(crate) fn mutating(script: &Script) -> Vec<String> {
    script
        .lines()
        .into_iter()
        .filter(|l| !read_only(l))
        .collect()
}

/// Nothing was changed: only questions were asked, nothing was written, and
/// the plan is still there.
fn assert_untouched(m: &Machine, script: &Script) {
    assert_eq!(mutating(script), Vec::<String>::new());
    let d = env_dir(m);
    for p in [
        "egress",
        "notes",
        "redacted",
        "empty",
        "id_ed25519",
        "ssh_host_ed25519_key",
        "known_hosts",
        "applied.json",
    ] {
        assert!(!d.join(p).exists(), "{p} was made");
    }
    assert!(!m.home.join("code/node_modules").exists());
    assert!(!state_dir(m).join("ssh_config").exists());
    assert!(d.join("plan.json").exists(), "the plan is kept");
}

pub(crate) fn count(script: &Script, prefix: &str) -> usize {
    script
        .lines()
        .iter()
        .filter(|l| l.starts_with(prefix))
        .count()
}

pub(crate) fn position(lines: &[String], line: &str) -> usize {
    lines
        .iter()
        .position(|l| l == line)
        .unwrap_or_else(|| panic!("`{line}` was not run; ran:\n{}", lines.join("\n")))
}

// ---- a first apply ----

/// The workspace's command line, as the engine layer builds it for this
/// fixture.
fn workspace_line(m: &Machine, desired: &Desired, volumes: &[(&str, u32)]) -> String {
    let d = env_dir(m);
    let inputs = WorkspaceInputs {
        volumes: volumes.iter().map(|(a, n)| ((*a).to_owned(), *n)).collect(),
        hidden: [("/work/secrets".to_owned(), d.join("notes/1"))].into(),
        redacted: [("/work/.env".to_owned(), d.join("redacted/2"))].into(),
        project_claude: [("/work".to_owned(), ProjectClaude::Empty(d.join("empty")))].into(),
        workspace_dir: Some(d.join("workspace")),
    };
    let args = commands::workspace_run("proj", desired, &inputs).unwrap();
    format!("podman {}", args.join(" "))
}

const NETS_LABELS: &str = "--label envctl.env=proj --label envctl.managed=1";
pub(crate) const SOCKET_LINE: &str = "podman system connection list --format json";
pub(crate) const INFO_LINE: &str = "podman info --format json";

#[test]
fn a_first_apply_runs_exactly_these_commands_in_this_order() {
    let m = fixture();
    plan(&m);
    let desired = saved_plan(&m);
    // Both volumes are new, so root's.
    let script = engine(&[], &[(&["exec", "-u", "root", WS.1, "stat"], root_owns())]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(r.err, "");

    let s = state_dir(&m).display().to_string();
    let proxy = commands::proxy_run("proj", &state_dir(&m)).unwrap();
    let expected = [
        SOCKET_LINE.to_owned(),
        INFO_LINE.to_owned(),
        "podman image exists localhost/envctl-egress-proxy:dev".into(),
        "podman image exists localhost/envctl-workspace:dev".into(),
        // What is there, before anything is changed.
        "podman network exists envctl-proj-int".into(),
        "podman network exists envctl-proj-out".into(),
        "podman volume exists envctl-proj-vol-1".into(),
        "podman volume exists envctl-proj-vol-2".into(),
        "podman volume exists envctl-proj-claude".into(),
        "podman secret exists envctl-proj-hostkey".into(),
        "podman secret exists envctl-proj-authkey".into(),
        "podman container exists envctl-proj-proxy".into(),
        "podman container exists envctl-proj-ws".into(),
        // The hidden folder lies inside the `rw` mount: checked again.
        SOCKET_LINE.to_owned(),
        INFO_LINE.to_owned(),
        format!("ssh-keygen -q -t ed25519 -N '' -C envctl-proj-client -f {s}/proj/id_ed25519"),
        format!(
            "ssh-keygen -q -t ed25519 -N '' -C envctl-proj-host -f {s}/proj/ssh_host_ed25519_key"
        ),
        format!("podman network create --internal {NETS_LABELS} envctl-proj-int"),
        format!("podman network create {NETS_LABELS} envctl-proj-out"),
        format!("podman volume create {NETS_LABELS} envctl-proj-vol-1"),
        format!("podman volume create {NETS_LABELS} envctl-proj-vol-2"),
        format!("podman volume create {NETS_LABELS} envctl-proj-claude"),
        format!(
            "podman secret create {NETS_LABELS} envctl-proj-hostkey {s}/proj/ssh_host_ed25519_key"
        ),
        format!("podman secret create {NETS_LABELS} envctl-proj-authkey {s}/proj/id_ed25519.pub"),
        format!("podman {}", proxy.join(" ")),
        workspace_line(
            &m,
            &desired,
            &[("/work/node_modules", 1), ("/home/agent/.cache", 2)],
        ),
        "podman exec -d -u root envctl-proj-ws /usr/local/sbin/envctl-runner".into(),
        "podman exec -u root envctl-proj-ws /usr/local/sbin/envctl-runner --probe".into(),
        // The volumes, once the runner is ready, in mount order.
        "podman exec -u root envctl-proj-ws stat -c %u /work/node_modules".into(),
        "podman exec -u root envctl-proj-ws chown agent:agent /work/node_modules".into(),
        "podman exec -u agent envctl-proj-ws chmod 2775 /work/node_modules".into(),
        "podman exec -u root envctl-proj-ws stat -c %u /home/agent/.cache".into(),
        "podman exec -u root envctl-proj-ws chown agent:agent /home/agent/.cache".into(),
        "podman exec -u agent envctl-proj-ws chmod 2775 /home/agent/.cache".into(),
    ];
    assert_eq!(script.lines(), expected);
}

fn root_owns() -> Reply {
    Reply::Says("0\n".into())
}

/// The commands that ran inside the workspace to look at or hand over a
/// volume.
fn volume_commands(script: &Script) -> Vec<String> {
    script
        .lines()
        .into_iter()
        .filter(|l| {
            ["stat ", "chown ", "chmod "]
                .iter()
                .any(|w| l.contains(&format!("envctl-proj-ws {w}")))
        })
        .collect()
}

#[test]
fn a_volume_that_agent_owns_already_is_only_asked_about() {
    let m = fixture();
    plan(&m);
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(
        volume_commands(&script),
        [
            "podman exec -u root envctl-proj-ws stat -c %u /work/node_modules",
            "podman exec -u root envctl-proj-ws stat -c %u /home/agent/.cache",
        ]
    );
}

#[test]
fn a_volume_owned_by_any_other_user_is_left_alone() {
    for owner in ["1001", "65534", "1"] {
        let m = fixture();
        plan(&m);
        let script = engine(
            &[],
            &[(
                &["exec", "-u", "root", WS.1, "stat"],
                Reply::Says(format!("{owner}\n")),
            )],
        );
        let r = apply(&m, &script);
        assert_eq!(r.code, 0, "{owner}: {}", r.err);
        assert_eq!(volume_commands(&script).len(), 2, "{owner}");
    }
}

#[test]
fn only_a_fresh_volume_is_handed_over() {
    let m = fixture();
    plan(&m);
    let script = engine(
        &[],
        &[(
            &[
                "exec",
                "-u",
                "root",
                WS.1,
                "stat",
                "-c",
                "%u",
                "/home/agent/.cache",
            ],
            root_owns(),
        )],
    );
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(
        volume_commands(&script),
        [
            "podman exec -u root envctl-proj-ws stat -c %u /work/node_modules",
            "podman exec -u root envctl-proj-ws stat -c %u /home/agent/.cache",
            "podman exec -u root envctl-proj-ws chown agent:agent /home/agent/.cache",
            "podman exec -u agent envctl-proj-ws chmod 2775 /home/agent/.cache",
        ]
    );
}

#[test]
fn the_claude_volume_is_never_prepared() {
    let m = fixture();
    plan(&m);
    let script = engine(&[], &[(&["exec", "-u", "root", WS.1, "stat"], root_owns())]);
    assert_eq!(apply(&m, &script).code, 0);
    assert!(
        !volume_commands(&script)
            .iter()
            .any(|l| l.contains("/home/claude")),
        "{:?}",
        script.lines()
    );
}

#[test]
fn a_failing_chown_is_a_step_failure_with_what_was_done_and_not() {
    let m = fixture();
    plan(&m);
    let script = engine(
        &[],
        &[
            (
                &["exec", "-u", "root", WS.1, "chown"],
                Reply::Fails("chown: Operation not permitted".into()),
            ),
            (&["exec", "-u", "root", WS.1, "stat"], root_owns()),
        ],
    );
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("was not fully applied"), "{}", r.err);
    assert!(r.err.contains("hand the volumes to `agent`"), "{}", r.err);
    assert!(
        r.err
            .contains("podman exec -u root envctl-proj-ws chown agent:agent /work/node_modules"),
        "{}",
        r.err
    );
    assert!(r.err.contains("Operation not permitted"), "{}", r.err);
    // The runner was started: it is done. The record is not.
    let (done, rest) = r.err.split_once("failed:").unwrap();
    assert!(done.contains("start the runner"), "{}", r.err);
    assert!(rest.contains("record what was applied"), "{}", r.err);
    assert!(!env_dir(&m).join("applied.json").exists());
    assert!(env_dir(&m).join("plan.json").exists());
    // It stopped at the first volume: no `chmod`, and no second volume.
    assert!(!script.lines().iter().any(|l| l.contains(" chmod ")));
    assert!(
        !script
            .lines()
            .iter()
            .any(|l| l.contains("stat -c %u /home/agent/.cache"))
    );
}

#[test]
fn a_failing_chmod_and_a_failing_stat_are_reported_too() {
    for (verb, extra) in [
        ("chmod", &["exec", "-u", "agent", WS.1, "chmod"][..]),
        ("stat", &["exec", "-u", "root", WS.1, "stat"][..]),
    ] {
        let m = fixture();
        plan(&m);
        let mut replies = vec![(extra, Reply::Fails("boom".into()))];
        if verb == "chmod" {
            replies.push((&["exec", "-u", "root", WS.1, "stat"], root_owns()));
        }
        let script = engine(&[], &replies);
        let r = apply(&m, &script);
        assert_eq!(r.code, 1, "{verb}");
        assert!(r.err.contains(verb), "{verb}: {}", r.err);
        assert!(r.err.contains("boom"), "{verb}: {}", r.err);
        assert!(!env_dir(&m).join("applied.json").exists(), "{verb}");
    }
}

#[test]
fn an_owner_that_is_not_a_user_id_is_refused_not_guessed() {
    let m = fixture();
    plan(&m);
    let script = engine(
        &[],
        &[(
            &["exec", "-u", "root", WS.1, "stat"],
            Reply::Says("root\n".into()),
        )],
    );
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("`root`"), "{}", r.err);
    assert!(r.err.contains("user id"), "{}", r.err);
    assert!(!script.lines().iter().any(|l| l.contains(" chown ")));
}

/// What the managed instructions say for `full_default`.
pub(crate) const FULL_DEFAULT_INSTRUCTIONS: &str = "# The limits of this environment

You are working in a sandbox. Its limits are on purpose and cannot be changed from inside.

## Folders and files

- `/work` is a folder and is writable.
- `/work/node_modules` is a volume and is writable. What you put there stays between sessions.
- `/home/agent/.cache` is a volume and is writable. What you put there stays between sessions.
- `/work/app.conf` is a file and is read-only.

## Hidden paths

- `/work/secrets` is hidden on purpose. It holds only a note, not the real contents.

## Redacted files

- `/work/.env` is redacted: every value is replaced by `REDACTED`, and only the values of `PORT` are shown.

## The network

The network reaches only the allowed hosts, through the proxy. Direct connections and DNS lookups are blocked on purpose.

The allowed hosts, as rules:

- `registry.npmjs.org`

## Git

Git works through Bash. The app's own git features are off on purpose.

## When something is missing

These limits cannot be changed from inside. When something is missing, such as a file, a secret, a host or a tool, do not search for a way around it: stop and ask the user.
";

#[test]
fn a_first_apply_writes_the_workspace_files_before_the_workspace_is_made() {
    let m = fixture();
    plan(&m);
    let dir = env_dir(&m).join("workspace");
    let seen = std::rc::Rc::new(std::cell::Cell::new(false));
    let (flag, watched) = (seen.clone(), dir.clone());
    let script = engine(&[], &[]).hook(&["run", "-d", "--name", WS.1], move || {
        let all = ["sshd.conf", "CLAUDE.md", "workspace.json"]
            .iter()
            .all(|f| watched.join(f).is_file());
        flag.set(all);
    });
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(
        seen.get(),
        "the files were not there when the workspace was made"
    );
    assert_eq!(mode(&dir), 0o755);
    for f in ["sshd.conf", "CLAUDE.md", "workspace.json"] {
        assert_eq!(mode(&dir.join(f)), 0o644, "{f}");
    }
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
    assert_eq!(read("CLAUDE.md"), FULL_DEFAULT_INSTRUCTIONS);
    assert_eq!(
        read("workspace.json"),
        r#"{"schema":1,"writable":["/work","/work/node_modules","/home/agent/.cache"]}"#
    );
    let sshd = read("sshd.conf");
    assert!(sshd.contains("AllowUsers claude\n"), "{sshd}");
    assert!(
        sshd.contains("KexAlgorithms mlkem768x25519-sha256,sntrup761x25519-sha512\n"),
        "{sshd}"
    );
    // Nothing from the host in the instructions.
    let home = m.home.display().to_string();
    assert!(!read("CLAUDE.md").contains(&home));
    assert!(!read("CLAUDE.md").contains(".local/state"));
    assert!(r.out.contains("write sshd's settings"), "{}", r.out);
}

// ---- group write on the rw folders ----

fn set_mode(p: &Path, m: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
}

/// Only the `rw` folder and a volume: the folder holds no other mount, so no
/// second check runs after the workspace is stopped.
const PLAIN: &str = r#"
envctl = 1
name = "proj"
mounts = [
  { host = "~/code", at = "/work", mode = "rw" },
  { at = "/home/agent/.cache", mode = "volume" },
]
[network]
allow = ["registry.npmjs.org"]
"#;

#[test]
fn apply_adds_group_write_to_a_rw_folder_and_changes_no_other_bit() {
    let m = fixture();
    let code = m.home.join("code");
    // Sticky, and no group write: only 0o020 may be added.
    set_mode(&code, 0o1755);
    plan(&m);
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let (cell, watched) = (seen.clone(), code.clone());
    let script = engine(&[], &[]).hook(&["run", "-d", "--name", WS.1], move || {
        cell.set(mode(&watched));
    });
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(mode(&code), 0o1775);
    assert_eq!(seen.get(), 0o1775, "before the workspace is created");
    assert!(r.out.contains("group write"), "{}", r.out);
    // What was applied: `plan` has nothing more to say about it.
    let r = plan(&m);
    assert!(!r.out.contains("group-writable"), "{}", r.out);
}

#[test]
fn a_folder_that_already_has_group_write_is_not_touched_and_not_listed() {
    let m = fixture();
    let code = m.home.join("code");
    set_mode(&code, 0o1770);
    let r = plan(&m);
    assert!(!r.out.contains("group-writable"), "{}", r.out);
    assert_eq!(apply(&m, &engine(&[], &[])).code, 0);
    assert_eq!(mode(&code), 0o1770);
}

#[test]
fn a_folder_that_gained_group_write_since_plan_is_not_a_difference() {
    let m = fixture();
    let code = m.home.join("code");
    set_mode(&code, 0o755);
    plan(&m);
    set_mode(&code, 0o775);
    let r = apply(&m, &engine(&[], &[]));
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(mode(&code), 0o775);
}

#[test]
fn a_folder_that_lost_group_write_since_plan_is_a_difference_and_nothing_is_changed() {
    let m = fixture();
    let code = m.home.join("code");
    plan(&m);
    set_mode(&code, 0o755);
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("saved plan is not what"), "{}", r.err);
    assert!(r.err.contains(&code.display().to_string()), "{}", r.err);
    assert!(r.err.contains("envctl plan proj"), "{}", r.err);
    assert_eq!(mode(&code), 0o755, "what was not approved is not done");
    assert_untouched(&m, &script);
}

/// Swap the `rw` folder for `swap` once the checks have run: the first
/// question about the engine's resources comes after them.
fn swapped_after_the_checks(m: &Machine, swap: impl Fn(&Path) + 'static) -> Script {
    let code = m.home.join("code");
    let done = std::cell::Cell::new(false);
    engine(&[], &[]).hook(&["network", "exists"], move || {
        if !done.replace(true) {
            swap(&code);
        }
    })
}

#[test]
fn a_symbolic_link_at_the_resolved_path_is_refused_before_anything_is_touched() {
    let m = fixture_with(PLAIN);
    let code = m.home.join("code");
    set_mode(&code, 0o755);
    plan(&m);
    let elsewhere = m.home.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    set_mode(&elsewhere, 0o755);
    let target = elsewhere.clone();
    let script = swapped_after_the_checks(&m, move |code| {
        std::fs::rename(code, code.with_file_name("moved")).unwrap();
        std::os::unix::fs::symlink(&target, code).unwrap();
    });
    let r = apply(&m, &script);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(r.err.contains("link"), "{}", r.err);
    assert!(r.err.contains(&code.display().to_string()), "{}", r.err);
    assert_eq!(mode(&elsewhere), 0o755, "the link's target is left alone");
    assert_eq!(mode(&m.home.join("moved")), 0o755);
    assert_eq!(mutating(&script), Vec::<String>::new());
    assert!(env_dir(&m).join("plan.json").exists());
    assert!(!env_dir(&m).join("applied.json").exists());
}

#[test]
fn a_path_that_is_no_longer_a_folder_is_refused_before_anything_is_touched() {
    let m = fixture_with(PLAIN);
    let code = m.home.join("code");
    set_mode(&code, 0o755);
    plan(&m);
    let script = swapped_after_the_checks(&m, |code| {
        std::fs::remove_dir_all(code).unwrap();
        std::fs::write(code, "now a file").unwrap();
        set_mode(code, 0o644);
    });
    let r = apply(&m, &script);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(r.err.contains("not a folder"), "{}", r.err);
    assert_eq!(mode(&code), 0o644);
    assert_eq!(mutating(&script), Vec::<String>::new());
}

#[test]
fn a_folder_that_lost_group_write_after_apply_is_a_live_change_apply_makes_alone() {
    let m = applied();
    let code = m.home.join("code");
    set_mode(&code, 0o755);
    plan(&m);
    let script = engine(ALL, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(mode(&code), 0o775);
    // A live change: no container is stopped, made or started.
    assert_eq!(mutating(&script), Vec::<String>::new());
    assert!(!env_dir(&m).join("plan.json").exists());
    assert!(r.out.contains("group write"), "{}", r.out);
}

#[test]
fn the_record_keeps_the_exact_text_of_the_environment_file() {
    let m = fixture_with(&format!("# a comment, kept\r\n{}\n\n", full_default()));
    plan(&m);
    let r = apply(&m, &engine(&[], &[]));
    assert_eq!(r.code, 0, "{}", r.err);
    let file = m.home.join(".config/envctl/environments/proj.toml");
    assert_eq!(
        applied_record(&m).source,
        std::fs::read_to_string(file).unwrap()
    );
}
#[test]
fn a_first_apply_writes_its_files_with_their_modes_and_the_record() {
    let m = fixture();
    plan(&m);
    let desired = saved_plan(&m);
    let r = apply(&m, &engine(&[], &[]));
    assert_eq!(r.code, 0, "{}", r.err);
    let d = env_dir(&m);
    let code = m.home.join("code");

    // Mount points, in the user's folder: the only thing made there.
    assert!(code.join("node_modules").is_dir());
    assert_eq!(mode(&code.join("node_modules")), 0o755);
    assert_eq!(std::fs::metadata(code.join("app.conf")).unwrap().len(), 0);
    assert_eq!(mode(&code.join("app.conf")), 0o644);
    assert!(!code.join(".claude").exists());

    // The proxy's allow-list.
    assert_eq!(
        std::fs::read_to_string(d.join("egress/policy.toml")).unwrap(),
        "allow = [\n  \"registry.npmjs.org\",\n]\n"
    );
    assert_eq!(mode(&d.join("egress/policy.toml")), 0o644);
    assert_eq!(mode(&d.join("egress")), 0o755);

    // Notes and copies, named after the mounts' positions.
    assert_eq!(
        std::fs::read_to_string(d.join("notes/1/NOTE.md")).unwrap(),
        envctl_config::HIDDEN_NOTE
    );
    assert_eq!(mode(&d.join("notes/1")), 0o755);
    assert_eq!(
        std::fs::read_to_string(d.join("redacted/2")).unwrap(),
        "PORT=8080\nSECRET=REDACTED\n"
    );
    assert_eq!(mode(&d.join("redacted/2")), 0o644);
    assert!(d.join("empty").is_dir());
    assert_eq!(mode(&d.join("empty")), 0o755);

    // Keys and the pinned host key.
    assert_eq!(mode(&d.join("id_ed25519")), 0o600);
    assert_eq!(mode(&d.join("ssh_host_ed25519_key")), 0o600);
    assert_eq!(
        std::fs::read_to_string(d.join("known_hosts")).unwrap(),
        "envctl-proj ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIenvctlprojhost\n"
    );

    // The record: the plan, with the volume numbers.
    assert_eq!(mode(&d.join("applied.json")), 0o600);
    let mut expected = desired;
    expected.volumes = Some(
        [
            ("/work/node_modules".to_owned(), 1),
            ("/home/agent/.cache".to_owned(), 2),
        ]
        .into(),
    );
    assert_eq!(record(&m), expected);

    // The SSH entries, from the records.
    let ssh = state_dir(&m).join("ssh_config");
    assert_eq!(mode(&ssh), 0o600);
    let entry = ssh_entry(
        "proj",
        Path::new(PODMAN),
        &state_dir(&m),
        KexName::PqOnly.kex(),
    );
    assert_eq!(
        std::fs::read_to_string(&ssh).unwrap(),
        render_ssh_config(&[("proj".to_owned(), entry.unwrap())])
    );

    // The plan is spent.
    assert!(!d.join("plan.json").exists());
    assert!(r.out.contains("proj"), "{}", r.out);
    assert!(r.out.contains("start the workspace"), "{}", r.out);
}

#[test]
fn a_second_apply_needs_a_new_plan() {
    let m = applied();
    let script = engine(ALL, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("no saved plan"), "{}", r.err);
    assert!(r.err.contains("envctl plan proj"), "{}", r.err);
    assert_eq!(script.lines(), Vec::<String>::new());
    assert_eq!(r.out, "");
}

#[test]
fn the_ssh_config_holds_every_environment_sorted() {
    let m = fixture();
    plan(&m);
    let mut other = sample();
    other.name = "aaa".into();
    other.ssh.alias = "envctl-aaa".into();
    other.ssh.kex = KexName::PqPreferred;
    let dir = state_dir(&m).join("aaa");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(
        dir.join("applied.json"),
        serde_json::to_vec(&Applied {
            desired: other,
            source: "x".into(),
        })
        .unwrap(),
    )
    .unwrap();
    let r = apply(&m, &engine(&[], &[]));
    assert_eq!(r.code, 0, "{}", r.err);
    let text = std::fs::read_to_string(state_dir(&m).join("ssh_config")).unwrap();
    let (a, p) = (text.find("Host envctl-aaa"), text.find("Host envctl-proj"));
    assert!(a.is_some() && p.is_some() && a < p, "{text}");
    assert!(text.contains("curve25519-sha256@libssh.org"), "{text}");
}

#[test]
fn a_record_of_another_environment_that_cannot_be_read_refuses_before_anything_is_done() {
    let m = fixture();
    plan(&m);
    let dir = state_dir(&m).join("zzz");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(dir.join("applied.json"), "garbage").unwrap();
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("zzz"), "{}", r.err);
    assert_untouched(&m, &script);
}

// ---- refusals ----

#[test]
fn without_a_saved_plan_apply_says_to_run_plan() {
    let m = fixture();
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("no saved plan for `proj`"), "{}", r.err);
    assert!(r.err.contains("envctl plan proj"), "{}", r.err);
    assert_eq!(script.lines(), Vec::<String>::new());
}

#[test]
fn a_plan_that_no_longer_matches_what_is_worked_out_is_refused_listing_what_differs() {
    let m = fixture();
    plan(&m);
    set_env(
        &m,
        &full(r#""registry.npmjs.org", "pypi.org""#, VOLUMES, ""),
    );
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("pypi.org"), "{}", r.err);
    assert!(r.err.contains("envctl plan proj"), "{}", r.err);
    assert_untouched(&m, &script);
    assert_eq!(script.lines(), [SOCKET_LINE, INFO_LINE]);
}

#[test]
fn a_plan_file_edited_after_plan_is_refused() {
    let m = fixture();
    plan(&m);
    let path = env_dir(&m).join("plan.json");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        text.replace("registry.npmjs.org", "evil.example.com"),
    )
    .unwrap();
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("evil.example.com"), "{}", r.err);
    assert!(r.err.contains("envctl plan proj"), "{}", r.err);
    assert_untouched(&m, &script);
}

#[test]
fn a_resolved_path_that_moved_since_plan_is_refused_showing_both() {
    let m = fixture_with(
        "envctl = 1\nname = \"proj\"\nmounts = [{ host = \"~/link\", at = \"/work\", mode = \"rw\" }]\n",
    );
    let (one, two) = (m.home.join("one"), m.home.join("two"));
    for p in [&one, &two] {
        std::fs::create_dir(p).unwrap();
    }
    let link = m.home.join("link");
    symlink(&one, &link).unwrap();
    plan(&m);
    std::fs::remove_file(&link).unwrap();
    symlink(&two, &link).unwrap();
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains(&one.display().to_string()), "{}", r.err);
    assert!(r.err.contains(&two.display().to_string()), "{}", r.err);
    assert!(r.err.contains("envctl plan proj"), "{}", r.err);
    assert_untouched(&m, &script);
}

#[test]
fn docker_chosen_after_plan_is_refused() {
    let m = fixture();
    plan(&m);
    set_env(&m, "envctl = 1\nname = \"proj\"\nengine = \"docker\"\n");
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("Docker"), "{}", r.err);
    assert_untouched(&m, &script);
}

#[test]
fn a_missing_image_is_refused_and_says_how_to_get_it() {
    let m = fixture();
    plan(&m);
    let proxy = "localhost/envctl-egress-proxy:dev";
    let script = engine(
        &[],
        &[(&["image", "exists", proxy], Reply::Fails(String::new()))],
    );
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains(proxy), "{}", r.err);
    assert!(r.err.contains("just proxy-image"), "{}", r.err);
    assert_untouched(&m, &script);

    let ws = "localhost/envctl-workspace:dev";
    let script = engine(
        &[],
        &[(&["image", "exists", ws], Reply::Fails(String::new()))],
    );
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains(ws), "{}", r.err);
    assert!(r.err.contains("not built yet"), "{}", r.err);
    assert!(r.err.contains("workspace image"), "{}", r.err);
    assert_untouched(&m, &script);
}

#[test]
fn podman_that_was_not_found_or_is_not_an_absolute_path_is_refused() {
    let m = fixture();
    plan(&m);
    for podman in [None, Some("bin/podman")] {
        let script = engine(&[], &[]);
        let keygen = WithKeygen(&script);
        let mut go = Go::new(&m, &keygen);
        if let Some(p) = podman {
            go = go.podman(p);
        }
        let r = go.run(&["apply", "proj", "--yes"]);
        assert_eq!(r.code, 1, "{podman:?}");
        assert!(
            r.err.contains("podman was not found in `PATH`"),
            "{}",
            r.err
        );
        assert_untouched(&m, &script);
    }
}

#[test]
fn without_a_terminal_yes_is_required() {
    let m = fixture();
    plan(&m);
    let script = engine(&[], &[]);
    let r = apply_args(&m, &script, &["apply", "proj"]);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("--yes"), "{}", r.err);
    assert_untouched(&m, &script);
}

/// One answer to the question, with a machine, a script and writers of its own.
fn terminal_case(answer: Option<&str>, goes_on: bool) {
    let m = fixture();
    plan(&m);
    let script = engine(&[], &[]);
    let keygen = WithKeygen(&script);
    let lines: Vec<&str> = answer.into_iter().collect();
    let r = Go::new(&m, &keygen)
        .podman(PODMAN)
        .terminal(&lines)
        .run(&["apply", "proj"]);
    assert!(
        r.out.contains("Changes to environment `proj`"),
        "{answer:?}: out: {} err: {}",
        r.out,
        r.err
    );
    assert!(
        r.out.contains("Apply these changes to proj? [y/N] "),
        "{answer:?}: {}",
        r.out
    );
    if goes_on {
        assert_eq!(r.code, 0, "{answer:?}: {}", r.err);
        assert!(!env_dir(&m).join("plan.json").exists());
    } else {
        assert_eq!(r.code, 1, "{answer:?}");
        assert!(r.err.contains("not applied"), "{answer:?}: {}", r.err);
        assert_untouched(&m, &script);
    }
}

#[test]
fn on_a_terminal_the_answer_y_goes_on() {
    terminal_case(Some("y"), true);
}

#[test]
fn on_a_terminal_the_answer_upper_yes_goes_on() {
    terminal_case(Some("YES"), true);
}

#[test]
fn on_a_terminal_the_answer_padded_yes_goes_on() {
    terminal_case(Some(" Yes "), true);
}

#[test]
fn on_a_terminal_the_answer_n_stops() {
    terminal_case(Some("n"), false);
}

#[test]
fn on_a_terminal_the_answer_no_stops() {
    terminal_case(Some("no"), false);
}

#[test]
fn on_a_terminal_the_answer_empty_stops() {
    terminal_case(Some(""), false);
}

#[test]
fn on_a_terminal_the_answer_yes_please_stops() {
    terminal_case(Some("yes please"), false);
}

#[test]
fn on_a_terminal_the_answer_yy_stops() {
    terminal_case(Some("yy"), false);
}

#[test]
fn on_a_terminal_the_answer_end_of_input_stops() {
    terminal_case(None, false);
}

#[test]
fn yes_skips_the_question_on_a_terminal_but_not_the_checks() {
    let m = fixture();
    plan(&m);
    let script = engine(&[], &[]);
    let keygen = WithKeygen(&script);
    // No answer is typed: asking would end in "not applied".
    let r = Go::new(&m, &keygen)
        .podman(PODMAN)
        .terminal(&[])
        .run(&["apply", "proj", "--yes"]);
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(!r.out.contains("[y/N]"), "{}", r.out);
    assert!(r.out.contains("Changes to environment `proj`"), "{}", r.out);

    let m = fixture();
    plan(&m);
    set_env(&m, &full(r#""other.example.com""#, VOLUMES, ""));
    let script = engine(&[], &[]);
    let keygen = WithKeygen(&script);
    let r = Go::new(&m, &keygen)
        .podman(PODMAN)
        .terminal(&[])
        .run(&["apply", "proj", "--yes"]);
    assert_eq!(r.code, 1, "--yes does not skip the comparison");
    assert_untouched(&m, &script);
}

#[test]
fn a_held_lock_refuses_without_asking_the_engine_anything() {
    let m = fixture();
    plan(&m);
    let uid = std::fs::metadata(&m.home).unwrap().uid();
    let _held = crate::store::open(&state_dir(&m), "proj", uid).unwrap();
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(
        r.err.contains(
            "another envctl command is working on environment `proj`; try again when it finishes"
        ),
        "{}",
        r.err
    );
    assert_eq!(script.lines(), Vec::<String>::new());
    assert!(env_dir(&m).join("plan.json").exists());
}

#[test]
fn a_resource_that_is_not_ours_is_refused_before_anything_is_stopped_or_made() {
    for (kind, name) in [
        ("network", "envctl-proj-out"),
        ("volume", "envctl-proj-vol-2"),
        ("volume", "envctl-proj-claude"),
        ("secret", "envctl-proj-authkey"),
        PROXY,
        WS,
    ] {
        let m = applied();
        set_env(
            &m,
            &full(
                r#""registry.npmjs.org", "pypi.org""#,
                &format!("{VOLUMES}\n  {{ at = \"/home/agent/.npm\", mode = \"volume\" }},"),
                "",
            ),
        );
        plan(&m);
        let script = engine(
            ALL,
            &[(
                &[kind, "inspect", "--format", "json", name],
                Reply::Says(foreign_json(kind)),
            )],
        );
        let r = apply(&m, &script);
        assert_eq!(r.code, 1, "{name}");
        assert!(r.err.contains(name), "{name}: {}", r.err);
        assert!(r.err.contains("labels"), "{name}: {}", r.err);
        assert_eq!(mutating(&script), Vec::<String>::new(), "{name}");
        assert!(env_dir(&m).join("plan.json").exists(), "{name}");
    }
}

// ---- changes of each cost ----

fn live_lines(extra: &[&str]) -> Vec<String> {
    let mut v = vec![
        SOCKET_LINE.to_owned(),
        INFO_LINE.to_owned(),
        "podman image exists localhost/envctl-egress-proxy:dev".into(),
        "podman image exists localhost/envctl-workspace:dev".into(),
        // An applied environment: are its containers still there?
        "podman container exists envctl-proj-proxy".into(),
        "podman container exists envctl-proj-ws".into(),
    ];
    v.extend(extra.iter().map(|s| (*s).to_owned()));
    v
}

fn with_two_rules() -> String {
    full(r#""registry.npmjs.org", "pypi.org""#, VOLUMES, "")
}

#[test]
fn a_live_change_rewrites_the_list_and_sends_hup_and_creates_stops_and_removes_nothing() {
    let m = applied();
    set_env(&m, &with_two_rules());
    plan(&m);
    let script = engine(ALL, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(
        script.lines(),
        live_lines(&[
            "podman container exists envctl-proj-proxy",
            "podman container inspect --format json envctl-proj-proxy",
            "podman container inspect --format json envctl-proj-proxy",
            "podman logs --since 1000000 envctl-proj-proxy",
            "podman kill --signal HUP envctl-proj-proxy",
            "podman logs --since 1000000 envctl-proj-proxy",
        ])
    );
    assert_eq!(
        mutating(&script),
        ["podman kill --signal HUP envctl-proj-proxy"]
    );
    assert_eq!(
        std::fs::read_to_string(env_dir(&m).join("egress/policy.toml")).unwrap(),
        "allow = [\n  \"registry.npmjs.org\",\n  \"pypi.org\",\n]\n"
    );
    assert_eq!(record(&m).proxy.allow, ["registry.npmjs.org", "pypi.org"]);
    assert_eq!(record(&m).volumes.unwrap().len(), 2, "the numbers are kept");
    assert!(!env_dir(&m).join("plan.json").exists());
    assert!(r.out.contains("reload"), "{}", r.out);
}

#[test]
fn the_log_is_read_again_until_the_proxy_has_reloaded() {
    let m = applied();
    set_env(&m, &with_two_rules());
    plan(&m);
    // Nothing logged: the wait is up to five seconds, in steps of 200 ms.
    let script = engine(ALL, &[(&["logs"], Reply::Says(String::new()))]);
    let keygen = WithKeygen(&script);
    let go = Go::new(&m, &keygen).podman(PODMAN);
    let r = go.run(&["apply", "proj", "--yes"]);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("reload"), "{}", r.err);
    let slept = go.clock.slept.borrow();
    assert!(slept.iter().all(|d| d.as_millis() == 200), "{slept:?}");
    assert_eq!(slept.iter().sum::<std::time::Duration>().as_secs(), 5);
    // The record and the plan are as they were.
    assert_eq!(record(&m).proxy.allow, ["registry.npmjs.org"]);
    assert!(env_dir(&m).join("plan.json").exists());
}

#[test]
fn a_reload_the_proxy_refused_fails_the_apply_and_says_why() {
    let m = applied();
    set_env(&m, &with_two_rules());
    plan(&m);
    let noise = format!("{{\"event\":\"start\",\"time_ms\":1}}\nnot json\n{RELOAD_FAILED}\n");
    let script = engine(
        ALL,
        &[(
            &["logs"],
            Reply::seq(vec![Reply::Says(String::new()), Reply::Says(noise)]),
        )],
    );
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("reload_failed"), "{}", r.err);
    assert!(r.err.contains("allow[1]"), "{}", r.err);
    assert!(r.err.contains("not done"), "{}", r.err);
    assert_eq!(record(&m).proxy.allow, ["registry.npmjs.org"]);
    assert!(env_dir(&m).join("plan.json").exists());
}

#[test]
fn a_live_change_with_the_proxy_stopped_writes_the_file_and_waits_for_the_next_up() {
    let m = applied();
    set_env(&m, &with_two_rules());
    plan(&m);
    let stopped = ours_json("container", false);
    let script = engine(
        ALL,
        &[(
            &[
                "container",
                "inspect",
                "--format",
                "json",
                "envctl-proj-proxy",
            ],
            Reply::Says(stopped),
        )],
    );
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(mutating(&script), Vec::<String>::new());
    assert!(r.out.contains("next `up`"), "{}", r.out);
    assert!(
        std::fs::read_to_string(env_dir(&m).join("egress/policy.toml"))
            .unwrap()
            .contains("pypi.org")
    );
    assert_eq!(record(&m).proxy.allow, ["registry.npmjs.org", "pypi.org"]);
}

#[test]
fn a_kex_change_recreates_the_workspace_with_the_new_sshd_settings_and_ssh_entry() {
    let m = applied();
    set_env(
        &m,
        &full(
            r#""registry.npmjs.org""#,
            VOLUMES,
            "[ssh]\nkex = \"pq-preferred\"",
        ),
    );
    let r = plan(&m);
    assert!(r.out.contains("restart"), "{}", r.out);
    let script = engine(ALL, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    let lines = script.lines();
    let stop = position(&lines, "podman stop -t 10 envctl-proj-ws");
    let rm = position(&lines, "podman rm envctl-proj-ws");
    let run = lines
        .iter()
        .position(|l| l.starts_with("podman run -d --name envctl-proj-ws"))
        .expect("the workspace was made again");
    assert!(stop < rm && rm < run, "{lines:?}");
    let wide = "KexAlgorithms mlkem768x25519-sha256,sntrup761x25519-sha512,curve25519-sha256,curve25519-sha256@libssh.org\n";
    let sshd = std::fs::read_to_string(env_dir(&m).join("workspace/sshd.conf")).unwrap();
    assert!(sshd.contains(wide), "{sshd}");
    let text = std::fs::read_to_string(state_dir(&m).join("ssh_config")).unwrap();
    assert!(text.contains("curve25519-sha256@libssh.org"), "{text}");
    assert_eq!(record(&m).ssh.kex, KexName::PqPreferred);
}

fn assert_kept_what_exists(script: &Script) {
    for prefix in [
        "podman network create",
        "podman volume create envctl-proj-vol-1",
        "podman volume create envctl-proj-vol-2",
        "podman volume create envctl-proj-claude",
        "ssh-keygen",
    ] {
        assert_eq!(count(script, prefix), 0, "{prefix}");
    }
    assert_eq!(count(script, "podman volume rm"), 0);
}

#[test]
fn a_restart_removes_and_recreates_the_workspace_and_its_secrets_and_keeps_the_volumes() {
    let m = applied();
    let key = std::fs::read(env_dir(&m).join("id_ed25519")).unwrap();
    set_env(
        &m,
        &full(
            r#""registry.npmjs.org""#,
            &format!("{VOLUMES}\n  {{ at = \"/home/agent/.npm\", mode = \"volume\" }},"),
            "",
        ),
    );
    plan(&m);
    let script = engine(ALL, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    let lines = script.lines();
    let at = |l: &str| position(&lines, l);
    assert!(at("podman stop -t 10 envctl-proj-ws") < at("podman rm envctl-proj-ws"));
    assert!(at("podman rm envctl-proj-ws") < at("podman secret rm envctl-proj-hostkey"));
    assert!(
        at("podman secret rm envctl-proj-hostkey") < at("podman secret rm envctl-proj-authkey")
    );
    assert!(
        at("podman secret rm envctl-proj-authkey")
            < at(&format!(
                "podman secret create {NETS_LABELS} envctl-proj-hostkey {}/proj/ssh_host_ed25519_key",
                state_dir(&m).display()
            ))
    );
    // The proxy keeps running with the list it has: it is told to reload.
    assert!(lines.contains(&"podman kill --signal HUP envctl-proj-proxy".to_owned()));
    assert_eq!(count(&script, "podman rm envctl-proj-proxy"), 0);
    assert_eq!(count(&script, "podman stop -t 10 envctl-proj-proxy"), 0);
    // Only the new volume is made.
    assert_eq!(
        count(&script, "podman volume create"),
        1,
        "{}",
        lines.join("\n")
    );
    assert_eq!(
        count(
            &script,
            &format!("podman volume create {NETS_LABELS} envctl-proj-vol-3")
        ),
        1
    );
    assert_kept_what_exists(&script);
    assert_eq!(count(&script, "podman run -d --name envctl-proj-ws"), 1);
    assert_eq!(count(&script, "podman run -d --name envctl-proj-proxy"), 0);
    assert_eq!(count(&script, "podman secret create"), 2);
    assert_eq!(
        std::fs::read(env_dir(&m).join("id_ed25519")).unwrap(),
        key,
        "the keys are not regenerated"
    );
    let numbers = record(&m).volumes.unwrap();
    assert_eq!(numbers["/home/agent/.npm"], 3);
    assert_eq!(numbers["/work/node_modules"], 1);
}

#[test]
fn a_volume_keeps_its_number_when_the_mounts_are_reordered() {
    let m = applied();
    set_env(
        &m,
        &full(
            r#""registry.npmjs.org""#,
            r#"{ at = "/home/agent/.cache", mode = "volume" },
  { at = "/work/node_modules", mode = "volume" },"#,
            "",
        ),
    );
    plan(&m);
    let script = engine(ALL, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(count(&script, "podman volume create"), 0);
    let run = script
        .lines()
        .into_iter()
        .find(|l| l.starts_with("podman run -d --name envctl-proj-ws"))
        .unwrap();
    assert!(
        run.contains("type=volume,src=envctl-proj-vol-1,dst=/work/node_modules"),
        "{run}"
    );
    assert!(
        run.contains("type=volume,src=envctl-proj-vol-2,dst=/home/agent/.cache"),
        "{run}"
    );
    let numbers = record(&m).volumes.unwrap();
    assert_eq!(numbers["/work/node_modules"], 1);
    assert_eq!(numbers["/home/agent/.cache"], 2);
}

#[test]
fn a_volume_whose_at_is_gone_stays_in_the_record() {
    let m = applied();
    set_env(
        &m,
        &full(
            r#""registry.npmjs.org""#,
            r#"{ at = "/home/agent/.cache", mode = "volume" },"#,
            "",
        ),
    );
    plan(&m);
    let r = apply(&m, &engine(ALL, &[]));
    assert_eq!(r.code, 0, "{}", r.err);
    let numbers = record(&m).volumes.unwrap();
    assert_eq!(numbers["/work/node_modules"], 1, "kept, not reused");
    assert_eq!(numbers["/home/agent/.cache"], 2);
}

#[test]
fn a_rebuild_is_a_restart_with_the_new_image() {
    let m = applied();
    // The image is the one thing the environment file cannot change yet:
    // change the record, so that the plan sees the difference.
    let path = env_dir(&m).join("applied.json");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        text.replace(
            "localhost/envctl-workspace:dev",
            "localhost/envctl-workspace:old",
        ),
    )
    .unwrap();
    plan(&m);
    let script = engine(ALL, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(count(&script, "podman stop -t 10 envctl-proj-ws"), 1);
    assert_eq!(count(&script, "podman run -d --name envctl-proj-ws"), 1);
    assert_eq!(record(&m).workspace.image, "localhost/envctl-workspace:dev");
}

#[test]
fn a_stale_plan_with_nothing_to_change_is_deleted_and_nothing_is_done() {
    let m = applied();
    let mut spent = applied_record(&m);
    spent.desired.volumes = None;
    std::fs::write(
        env_dir(&m).join("plan.json"),
        serde_json::to_vec(&spent).unwrap(),
    )
    .unwrap();
    let script = engine(ALL, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(r.out.contains("nothing to change"), "{}", r.out);
    assert!(!env_dir(&m).join("plan.json").exists());
    assert_eq!(mutating(&script), Vec::<String>::new());
}

// ---- re-validation ----

#[test]
fn a_path_that_changes_after_the_workspace_is_stopped_refuses_and_says_it_is_stopped() {
    let m = fixture_with(
        "envctl = 1\nname = \"proj\"\nmounts = [\n  { host = \"~/code\", at = \"/work\", mode = \"rw\" },\n  { host = \"~/code/link\", at = \"/work/ro\", mode = \"ro\" },\n]\n",
    );
    let (a, b) = (m.home.join("code/a"), m.home.join("code/b"));
    for p in [&a, &b] {
        std::fs::create_dir(p).unwrap();
    }
    let link = m.home.join("code/link");
    symlink(&a, &link).unwrap();
    plan(&m);
    // Between the first check and the stop: the agent re-points the link.
    let (l, target) = (link.clone(), b.clone());
    let script = engine(&[], &[]).hook(&["container", "exists", "envctl-proj-ws"], move || {
        std::fs::remove_file(&l).unwrap();
        symlink(&target, &l).unwrap();
    });
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("workspace is stopped"), "{}", r.err);
    assert!(r.err.contains("envctl plan proj"), "{}", r.err);
    assert!(r.err.contains(&b.display().to_string()), "{}", r.err);
    let lines = script.lines();
    assert!(lines.iter().all(|l| !l.contains(" create ")), "{lines:?}");
    assert_eq!(count(&script, "podman run"), 0);
    assert!(!env_dir(&m).join("applied.json").exists());
    assert!(env_dir(&m).join("plan.json").exists());
}

#[test]
fn a_restart_that_finds_a_changed_path_after_the_stop_says_what_was_stopped() {
    let env = |more: &str| {
        format!(
            "envctl = 1\nname = \"proj\"\nmounts = [\n  {{ host = \"~/code\", at = \"/work\", mode = \"rw\" }},\n  {{ host = \"~/code/link\", at = \"/work/ro\", mode = \"ro\" }},\n  {more}\n]\n"
        )
    };
    let m = fixture_with(&env(""));
    let (a, b) = (m.home.join("code/a"), m.home.join("code/b"));
    for p in [&a, &b] {
        std::fs::create_dir(p).unwrap();
    }
    let link = m.home.join("code/link");
    symlink(&a, &link).unwrap();
    plan(&m);
    assert_eq!(apply(&m, &engine(&[], &[])).code, 0);
    set_env(
        &m,
        &env(r#"{ at = "/home/agent/.cache", mode = "volume" },"#),
    );
    plan(&m);
    let l = link.clone();
    let script = engine(
        &[
            ("network", "envctl-proj-int"),
            ("network", "envctl-proj-out"),
            ("volume", "envctl-proj-claude"),
            ("secret", "envctl-proj-hostkey"),
            ("secret", "envctl-proj-authkey"),
            PROXY,
            WS,
        ],
        &[],
    )
    .hook(&["rm", "envctl-proj-ws"], move || {
        std::fs::remove_file(&l).unwrap();
        symlink(&b, &l).unwrap();
    });
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("workspace is stopped"), "{}", r.err);
    assert!(r.err.contains("envctl plan proj"), "{}", r.err);
    assert!(r.err.contains("stop and remove the workspace"), "{}", r.err);
    assert_eq!(count(&script, "podman run"), 0);
    assert_eq!(count(&script, "podman secret create"), 0);
    assert!(env_dir(&m).join("plan.json").exists());
}

#[test]
fn nothing_inside_an_rw_mount_means_no_second_check() {
    let m = fixture_with(
        "envctl = 1\nname = \"proj\"\nmounts = [{ host = \"~/code\", at = \"/work\", mode = \"ro\" }]\n",
    );
    plan(&m);
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(count(&script, INFO_LINE), 1);
}

// ---- mount points ----

#[test]
fn nested_mount_points_are_made_parents_first_and_nothing_else() {
    let m = fixture_with(
        "envctl = 1\nname = \"proj\"\nmounts = [\n  { host = \"~/code\", at = \"/work\", mode = \"rw\" },\n  { at = \"/work/deep/er\", mode = \"volume\" },\n]\n",
    );
    plan(&m);
    let r = apply(&m, &engine(&[], &[]));
    assert_eq!(r.code, 0, "{}", r.err);
    let deep = m.home.join("code/deep");
    assert_eq!(mode(&deep), 0o755);
    assert_eq!(mode(&deep.join("er")), 0o755);
    let mut made: Vec<_> = std::fs::read_dir(m.home.join("code"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    made.sort();
    assert_eq!(made, [".env", "deep", "secrets"], "{made:?}");
}

#[test]
fn a_mount_point_that_a_failed_run_made_does_not_stop_the_next_run() {
    let m = fixture();
    plan(&m);
    let r = apply(
        &m,
        &engine(
            &[],
            &[(
                &["run", "-d", "--name", "envctl-proj-ws"],
                Reply::Fails("boom".into()),
            )],
        ),
    );
    assert_eq!(r.code, 1);
    assert!(m.home.join("code/node_modules").is_dir());
    // The plan listed it; it exists now. The plan is still good.
    let r = apply(&m, &engine(&[], &[]));
    assert_eq!(r.code, 0, "{}", r.err);
}

// ---- project settings ----

#[test]
fn a_project_with_its_own_claude_folder_keeps_it_and_one_without_gets_the_empty_folder() {
    let m = fixture();
    std::fs::create_dir(m.home.join("code/.claude")).unwrap();
    plan(&m);
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    let code = m.home.join("code");
    let run = script
        .lines()
        .into_iter()
        .find(|l| l.starts_with("podman run -d --name envctl-proj-ws"))
        .unwrap();
    assert!(
        run.contains(&format!(
            "type=bind,src={}/.claude,dst=/work/.claude,ro",
            code.display()
        )),
        "{run}"
    );
    assert!(!env_dir(&m).join("empty").exists());
}

#[test]
fn a_claude_entry_that_is_a_link_stops_the_apply() {
    let m = fixture();
    symlink(&m.home, m.home.join("code/.claude")).unwrap();
    plan(&m);
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("symbolic link"), "{}", r.err);
    assert_eq!(count(&script, "podman run"), 0);
    assert!(!env_dir(&m).join("applied.json").exists());
}

// ---- keys ----

#[test]
fn keys_that_exist_are_not_regenerated_and_a_half_pair_is_refused() {
    let m = fixture();
    plan(&m);
    let d = env_dir(&m);
    for name in ["id_ed25519", "ssh_host_ed25519_key"] {
        std::fs::write(d.join(name), format!("old {name}\n")).unwrap();
        std::fs::write(
            d.join(format!("{name}.pub")),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIold old\n",
        )
        .unwrap();
        std::fs::set_permissions(d.join(name), std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(count(&script, "ssh-keygen"), 0);
    assert_eq!(
        std::fs::read_to_string(d.join("id_ed25519")).unwrap(),
        "old id_ed25519\n"
    );
    assert_eq!(mode(&d.join("id_ed25519")), 0o600, "and made private");
    assert_eq!(
        std::fs::read_to_string(d.join("known_hosts")).unwrap(),
        "envctl-proj ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIold\n"
    );

    let m = fixture();
    plan(&m);
    std::fs::write(env_dir(&m).join("id_ed25519"), "lonely\n").unwrap();
    let script = engine(&[], &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("id_ed25519"), "{}", r.err);
    assert_eq!(count(&script, "ssh-keygen"), 0);
    assert_eq!(
        std::fs::read_to_string(env_dir(&m).join("id_ed25519")).unwrap(),
        "lonely\n"
    );
}

// ---- failures in the middle ----

const WS_RUN: &[&str] = &["run", "-d", "--name", "envctl-proj-ws"];

#[test]
fn a_failure_at_the_workspace_says_what_was_done_what_failed_and_what_was_not() {
    let m = fixture();
    plan(&m);
    let script = engine(&[], &[(WS_RUN, Reply::Fails("Error: boom\n".into()))]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    let err = &r.err;
    let (done, failed, not_done) = (
        err.find("done:").unwrap_or(usize::MAX),
        err.find("failed:").unwrap_or(usize::MAX),
        err.find("not done:").unwrap_or(usize::MAX),
    );
    assert!(done < failed && failed < not_done, "{err}");
    assert!(err[done..failed].contains("create the networks"), "{err}");
    assert!(err[done..failed].contains("start the proxy"), "{err}");
    assert!(
        err[failed..not_done].contains("start the workspace"),
        "{err}"
    );
    assert!(
        err[failed..not_done].contains("podman run -d --name envctl-proj-ws"),
        "{err}"
    );
    assert!(err[failed..not_done].contains("Error: boom"), "{err}");
    assert!(err[not_done..].contains("start the runner"), "{err}");
    assert!(err[not_done..].contains("record what was applied"), "{err}");
    assert!(!err[not_done..].contains("start the proxy"), "{err}");
    // No record, no SSH entry, and the plan stays.
    let d = env_dir(&m);
    assert!(!d.join("applied.json").exists());
    assert!(!state_dir(&m).join("ssh_config").exists());
    assert!(d.join("plan.json").exists());
    // The steps stop at the first failure.
    assert_eq!(count(&script, "podman exec"), 0);
}

#[test]
fn running_again_after_a_failure_reuses_what_exists_and_finishes() {
    let m = fixture();
    plan(&m);
    let r = apply(
        &m,
        &engine(&[], &[(WS_RUN, Reply::Fails("Error: boom".into()))]),
    );
    assert_eq!(r.code, 1);
    let keys = std::fs::read(env_dir(&m).join("ssh_host_ed25519_key")).unwrap();

    // The first run made everything but the workspace.
    let made: Vec<_> = ALL.iter().copied().filter(|r| *r != WS).collect();
    let script = engine(&made, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(count(&script, "podman network create"), 0);
    assert_eq!(count(&script, "podman volume create"), 0);
    assert_eq!(count(&script, "podman secret create"), 0);
    assert_eq!(count(&script, "podman run -d --name envctl-proj-proxy"), 0);
    assert_eq!(count(&script, "ssh-keygen"), 0);
    assert_eq!(count(&script, "podman run -d --name envctl-proj-ws"), 1);
    assert_eq!(count(&script, "podman exec -d"), 1);
    assert_eq!(
        std::fs::read(env_dir(&m).join("ssh_host_ed25519_key")).unwrap(),
        keys
    );
    assert!(env_dir(&m).join("applied.json").exists());
    assert!(!env_dir(&m).join("plan.json").exists());
}

#[test]
fn a_stopped_proxy_that_exists_is_started_not_created() {
    let m = fixture();
    plan(&m);
    let stopped = ours_json("container", false);
    let made: Vec<_> = ALL.iter().copied().filter(|r| *r != WS).collect();
    let script = engine(
        &made,
        &[(
            &[
                "container",
                "inspect",
                "--format",
                "json",
                "envctl-proj-proxy",
            ],
            Reply::Says(stopped),
        )],
    );
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(count(&script, "podman start envctl-proj-proxy"), 1);
    assert_eq!(count(&script, "podman run -d --name envctl-proj-proxy"), 0);
    assert_eq!(count(&script, "podman kill"), 0, "it reads the new file");
}

#[test]
fn a_runner_that_never_comes_up_fails_after_ten_seconds_of_waiting() {
    let m = fixture();
    plan(&m);
    let script = engine(
        &[],
        &[(
            &[
                "exec",
                "-u",
                "root",
                "envctl-proj-ws",
                "/usr/local/sbin/envctl-runner",
                "--probe",
            ],
            Reply::Fails(String::new()),
        )],
    );
    let keygen = WithKeygen(&script);
    let go = Go::new(&m, &keygen).podman(PODMAN);
    let r = go.run(&["apply", "proj", "--yes"]);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("did not answer on its socket"), "{}", r.err);
    assert!(r.err.contains("envctl-runner --probe"), "{}", r.err);
    assert!(!r.err.contains("test -S"), "{}", r.err);
    assert!(r.err.contains("runner.sock"), "{}", r.err);
    let slept = go.clock.slept.borrow();
    assert!(slept.iter().all(|d| d.as_millis() == 200), "{slept:?}");
    assert_eq!(slept.iter().sum::<std::time::Duration>().as_secs(), 10);
    assert!(!env_dir(&m).join("applied.json").exists());
}

#[test]
fn a_command_that_does_not_finish_is_a_failed_step() {
    let m = fixture();
    plan(&m);
    let script = engine(&[], &[(&["network", "create"], Reply::TimedOut)]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("podman network create"), "{}", r.err);
    assert!(r.err.contains("did not finish"), "{}", r.err);
    assert!(!env_dir(&m).join("applied.json").exists());
}

// ---- the reload check does not trust an old event ----

fn live_with_logs(baseline: &str, after: &str) -> (Machine, Ran) {
    let m = applied();
    set_env(&m, &with_two_rules());
    plan(&m);
    let script = engine(
        ALL,
        &[(
            &["logs"],
            Reply::seq(vec![
                Reply::Says(baseline.into()),
                Reply::Says(after.into()),
            ]),
        )],
    );
    let r = apply(&m, &script);
    (m, r)
}

#[test]
fn an_old_reload_in_the_same_second_does_not_hide_a_new_failure() {
    let after = format!("{RELOAD}\n{RELOAD_FAILED}\n");
    let (m, r) = live_with_logs(&format!("{RELOAD}\n"), &after);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(r.err.contains("reload_failed"), "{}", r.err);
    assert_eq!(record(&m).proxy.allow, ["registry.npmjs.org"]);
}

#[test]
fn an_old_failure_does_not_fail_a_new_reload() {
    let before = format!("{RELOAD_FAILED}\n");
    let (m, r) = live_with_logs(&before, &format!("{before}{RELOAD}\n"));
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(record(&m).proxy.allow, ["registry.npmjs.org", "pypi.org"]);
}

#[test]
fn any_new_failure_fails_even_when_a_reload_follows_it() {
    let after = format!("{RELOAD_FAILED}\n{RELOAD}\n");
    let (_m, r) = live_with_logs("", &after);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("reload_failed"), "{}", r.err);
}

#[test]
fn no_new_event_within_the_time_limit_fails() {
    let old = format!("{RELOAD}\n");
    let (_m, r) = live_with_logs(&old, &old);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("neither"), "{}", r.err);
}

// ---- a container removed by hand ----

fn all_but(gone: (&str, &str)) -> Vec<(&'static str, &'static str)> {
    ALL.iter().filter(|e| **e != gone).copied().collect()
}

#[test]
fn a_workspace_removed_by_hand_is_made_again_and_everything_else_is_reused() {
    let m = applied();
    let before = applied_record(&m);
    let there = all_but(WS);
    let r = plan_on(&m, &engine(&there, &[]));
    assert!(r.out.contains("envctl-proj-ws"), "{}", r.out);
    assert!(env_dir(&m).join("plan.json").exists());

    let script = engine(&there, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(!r.out.contains("nothing to change"), "{}", r.out);
    assert_eq!(count(&script, "podman run -d --name envctl-proj-ws"), 1);
    assert_eq!(count(&script, "podman exec -d -u root envctl-proj-ws"), 1);
    for never in [
        "podman network create",
        "podman volume create",
        "podman secret create",
        "podman secret rm",
        "podman stop",
        "podman rm",
        "podman run -d --name envctl-proj-proxy",
        "ssh-keygen",
    ] {
        assert_eq!(count(&script, never), 0, "{never}");
    }
    // The proxy, which was running, is told to reload the same list.
    assert_eq!(count(&script, "podman kill --signal HUP"), 1);
    assert!(!env_dir(&m).join("plan.json").exists());
    // The mount points exist now, so the record no longer lists them.
    let mut after = applied_record(&m);
    assert!(after.desired.to_create.is_empty());
    after
        .desired
        .to_create
        .clone_from(&before.desired.to_create);
    assert_eq!(after, before, "the record is what it was");
}

#[test]
fn a_proxy_removed_by_hand_is_made_again_and_the_workspace_is_recreated() {
    let m = applied();
    let there = all_but(PROXY);
    plan_on(&m, &engine(&there, &[]));
    let script = engine(&there, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(count(&script, "podman run -d --name envctl-proj-proxy"), 1);
    assert_eq!(count(&script, "podman stop -t 10 envctl-proj-ws"), 1);
    assert_eq!(count(&script, "podman run -d --name envctl-proj-ws"), 1);
    assert_eq!(count(&script, "podman network create"), 0);
    assert_eq!(count(&script, "podman volume create"), 0);
}

// ---- a mistyped name ----

#[test]
fn a_mistyped_name_refuses_and_creates_nothing_in_the_state_folder() {
    let m = fixture();
    let script = engine(&[], &[]);
    let r = apply_args(&m, &script, &["apply", "typo", "--yes"]);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("typo.toml"), "{}", r.err);
    assert!(!state_dir(&m).join("typo").exists());
    assert_eq!(script.lines(), Vec::<String>::new());
}

// ---- a file whose text changed but whose meaning did not ----

const SENTENCE: &str =
    "the environment file's text changed, but nothing it describes did; apply records the new text";

fn plan_json(m: &Machine) -> serde_json::Value {
    let r = go(m, &engine(&[PROXY, WS], &[]), &["plan", "proj", "--json"]);
    assert_eq!(r.code, 0, "{}", r.err);
    serde_json::from_str(&r.out).unwrap()
}

fn env_text(m: &Machine) -> String {
    std::fs::read_to_string(m.home.join(".config/envctl/environments/proj.toml")).unwrap()
}

#[test]
fn a_comment_only_edit_is_a_live_text_change_and_the_plan_is_saved() {
    let m = applied();
    let new = format!("{}# a comment\n", env_text(&m));
    set_env(&m, &new);
    let v = plan_json(&m);
    assert_eq!(v["nothing_to_change"], false);
    assert_eq!(v["changes"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["changes"][0]["cost"], "live");
    assert_eq!(v["changes"][0]["kind"], "file_text_changed");
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(env_dir(&m).join("plan.json")).unwrap()).unwrap();
    assert_eq!(saved["source"], new.as_str());
    let r = plan(&m);
    assert!(r.out.contains(SENTENCE), "{}", r.out);
}

#[test]
fn with_no_text_change_plan_still_says_nothing_to_change() {
    let m = applied();
    let v = plan_json(&m);
    assert_eq!(v["nothing_to_change"], true);
    assert_eq!(v["changes"], serde_json::json!([]));
    assert!(!env_dir(&m).join("plan.json").exists());
}

#[test]
fn applying_a_text_change_rewrites_only_the_record() {
    let m = applied();
    let new = format!("{}# a comment\n", env_text(&m));
    set_env(&m, &new);
    plan(&m);
    let ssh_config = std::fs::read(state_dir(&m).join("ssh_config")).unwrap();
    let policy = std::fs::read(env_dir(&m).join("egress/policy.toml")).unwrap();
    let before = applied_record(&m);
    let script = engine(ALL, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(mutating(&script), Vec::<String>::new());
    assert_eq!(count(&script, "podman kill"), 0);
    assert_eq!(
        std::fs::read(state_dir(&m).join("ssh_config")).unwrap(),
        ssh_config
    );
    assert_eq!(
        std::fs::read(env_dir(&m).join("egress/policy.toml")).unwrap(),
        policy
    );
    let after = applied_record(&m);
    assert_eq!(after.source, new);
    // The mount points exist now, so the record no longer lists them.
    let mut after = after;
    after
        .desired
        .to_create
        .clone_from(&before.desired.to_create);
    assert_eq!(after.desired, before.desired);
    assert!(!env_dir(&m).join("plan.json").exists());
    // And status agrees.
    let s = go(
        &m,
        &Script::new().on(&["ps"], Reply::Says("[]".into())),
        &["status", "proj", "--json"],
    );
    let v: serde_json::Value = serde_json::from_str(&s.out).unwrap();
    assert_eq!(v["environments"][0]["file"], "unchanged");
}

#[test]
fn a_file_edited_again_between_plan_and_apply_is_refused() {
    let m = applied();
    let text = env_text(&m);
    set_env(&m, &format!("{text}# one\n"));
    plan(&m);
    set_env(&m, &format!("{text}# two\n"));
    let script = engine(ALL, &[]);
    let r = apply(&m, &script);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(r.err.contains("text"), "{}", r.err);
    assert!(r.err.contains("envctl plan proj"), "{}", r.err);
    assert_eq!(mutating(&script), Vec::<String>::new());
    assert_eq!(applied_record(&m).source, text);
    assert!(env_dir(&m).join("plan.json").exists());
}

#[test]
fn a_text_change_asks_the_question_like_any_other() {
    let m = applied();
    set_env(&m, &format!("{}# a comment\n", env_text(&m)));
    plan(&m);
    let script = engine(ALL, &[]);
    let r = apply_args(&m, &script, &["apply", "proj"]);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("--yes"), "{}", r.err);
    assert_eq!(mutating(&script), Vec::<String>::new());
}

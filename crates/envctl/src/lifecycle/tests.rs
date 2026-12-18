//! `envctl up` and `envctl down` against a fake engine (`Script`) and a
//! temporary home whose environment has been applied once.

use crate::apply::tests::{
    INFO_LINE, SOCKET_LINE, VOLUMES, applied, env_dir, fixture, foreign_json, full, full_default,
    ours_json, set_env, state_dir,
};
use crate::testutil::{INFO, Machine, Ran, Reply, Script, go, info_json};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

const PROXY: &str = "envctl-proj-proxy";
const WS: &str = "envctl-proj-ws";
const PROBE_BIN: &str = "/usr/local/sbin/envctl-runner";
const PROBE: &str = "podman exec -u root envctl-proj-ws /usr/local/sbin/envctl-runner --probe";
const START_RUNNER: &str = "podman exec -d -u root envctl-proj-ws /usr/local/sbin/envctl-runner";

#[derive(Clone, Copy, PartialEq, Eq)]
enum St {
    Running,
    Stopped,
    Missing,
}

/// A Podman where the proxy and the workspace are in these states, and the
/// runner's probe gives these answers in turn (`true`: it listens).
/// What `base` answers comes first.
fn engine(base: Script, proxy: St, ws: St, socket: &[bool]) -> Script {
    let mut s = base;
    for (name, st) in [(PROXY, proxy), (WS, ws)] {
        if st == St::Missing {
            s = s.on(&["container", "exists", name], Reply::Fails(String::new()));
        } else {
            s = s.on(&["container", "exists", name], Reply::Says(String::new()));
            s = s.on(
                &["container", "inspect", "--format", "json", name],
                Reply::Says(ours_json("container", st == St::Running)),
            );
        }
    }
    let replies = socket
        .iter()
        .map(|there| {
            if *there {
                Reply::Says(String::new())
            } else {
                Reply::Fails(String::new())
            }
        })
        .collect();
    s.on(
        &["exec", "-u", "root", WS, PROBE_BIN, "--probe"],
        Reply::seq(replies),
    )
    // The volumes are `agent`'s already, unless a test says otherwise.
    .on(
        &["exec", "-u", "root", WS, "stat"],
        Reply::Says("1000\n".into()),
    )
    .on(INFO, Reply::Says(info_json(true, "5.8.11")))
    .on::<&str>(&[], Reply::Says(String::new()))
}

fn up(m: &Machine, script: &Script) -> Ran {
    go(m, script, &["up", "proj"])
}

fn down(m: &Machine, script: &Script) -> Ran {
    go(m, script, &["down", "proj"])
}

/// What was started, stopped or run, of everything that was asked.
fn acted(script: &Script) -> Vec<String> {
    script
        .lines()
        .into_iter()
        .filter(|l| {
            [
                "podman start ",
                "podman stop ",
                "podman exec -d ",
                "podman run ",
                "podman rm ",
                "podman network ",
                "podman volume ",
                "podman secret ",
            ]
            .iter()
            .any(|p| l.starts_with(p))
                && !l.contains(" exists ")
                && !l.contains(" inspect ")
        })
        .collect()
}

fn exists_and_inspect(name: &str) -> [String; 2] {
    [
        format!("podman container exists {name}"),
        format!("podman container inspect --format json {name}"),
    ]
}

fn redacted_copy(m: &Machine) -> PathBuf {
    env_dir(m).join("redacted/2")
}

fn write_env(m: &Machine, text: &str) {
    std::fs::write(m.home.join("code/.env"), text).unwrap();
}

// ---- up ----

#[test]
fn up_from_fully_stopped_runs_exactly_these_commands_in_this_order() {
    let m = applied();
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(r.err, "");

    let mut expected = vec![SOCKET_LINE.to_owned(), INFO_LINE.to_owned()];
    expected.extend(exists_and_inspect(PROXY));
    expected.extend(exists_and_inspect(WS));
    expected.extend([
        format!("podman start {PROXY}"),
        format!("podman start {WS}"),
        // Not there yet: started, and waited for.
        PROBE.to_owned(),
        START_RUNNER.to_owned(),
        PROBE.to_owned(),
        // Then each volume, in the record's mount order: `agent`'s already.
        format!("podman exec -u root {WS} stat -c %u /work/node_modules"),
        format!("podman exec -u root {WS} stat -c %u /home/agent/.cache"),
    ]);
    assert_eq!(script.lines(), expected);
    assert!(r.out.contains("Started environment `proj`"), "{}", r.out);
    for what in [PROXY, WS, "runner"] {
        assert!(r.out.contains(what), "{what}: {}", r.out);
    }
}

#[test]
fn up_rewrites_the_redacted_copy_between_starting_the_proxy_and_the_workspace() {
    let m = applied();
    assert!(
        std::fs::read_to_string(redacted_copy(&m))
            .unwrap()
            .contains("PORT=8080")
    );
    write_env(&m, "PORT=9090\nSECRET=hunter2\n");
    let seen: Rc<RefCell<Vec<(&str, String)>>> = Rc::default();
    let snap = |label: &'static str| {
        let (seen, path) = (Rc::clone(&seen), redacted_copy(&m));
        move || {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            seen.borrow_mut().push((label, text));
        }
    };
    let base = Script::new()
        .hook(&["start", PROXY], snap("proxy"))
        .hook(&["start", WS], snap("workspace"));
    let script = engine(base, St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    let seen = seen.borrow();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].1.contains("PORT=8080"), "{seen:?}");
    assert!(seen[1].1.contains("PORT=9090"), "{seen:?}");
    assert!(!seen[1].1.contains("hunter2"), "{seen:?}");
    // The hidden note is there too.
    assert!(env_dir(&m).join("notes/1/NOTE.md").exists());
}

#[test]
fn up_rewrites_the_workspace_files_before_starting_the_workspace() {
    let m = applied();
    let dir = env_dir(&m).join("workspace");
    std::fs::remove_dir_all(&dir).unwrap();
    let seen: Rc<RefCell<Vec<bool>>> = Rc::default();
    let (flag, watched) = (Rc::clone(&seen), dir.clone());
    let base = Script::new().hook(&["start", WS], move || {
        let all = ["sshd.conf", "CLAUDE.md", "workspace.json"]
            .iter()
            .all(|f| watched.join(f).is_file());
        flag.borrow_mut().push(all);
    });
    let script = engine(base, St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(*seen.borrow(), [true]);
    assert_eq!(
        std::fs::read_to_string(dir.join("CLAUDE.md")).unwrap(),
        crate::apply::tests::FULL_DEFAULT_INSTRUCTIONS
    );
    assert_eq!(crate::apply::tests::mode(&dir), 0o755);
    assert_eq!(crate::apply::tests::mode(&dir.join("sshd.conf")), 0o644);
}

#[test]
fn up_starts_the_runner_when_its_socket_file_is_there_but_nobody_listens() {
    // The socket file outlives a stopped container: the probe says exit 1
    // (nobody listens), then 0 once the runner is up.
    let m = applied();
    let base = Script::new().on(
        &["exec", "-u", "root", WS, PROBE_BIN, "--probe"],
        Reply::seq(vec![
            Reply::Fails(String::new()),
            Reply::Says(String::new()),
        ]),
    );
    let script = engine(base, St::Running, St::Running, &[true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    let lines = script.lines();
    assert_eq!(
        lines.iter().filter(|l| l.as_str() == START_RUNNER).count(),
        1,
        "{lines:?}"
    );
    let first = crate::apply::tests::position(&lines, PROBE);
    let start = crate::apply::tests::position(&lines, START_RUNNER);
    assert!(first < start, "{lines:?}");
}

#[test]
fn up_hands_a_fresh_volume_to_agent_after_the_runner_is_ready() {
    let m = applied();
    let base = Script::new().on(
        &[
            "exec",
            "-u",
            "root",
            WS,
            "stat",
            "-c",
            "%u",
            "/home/agent/.cache",
        ],
        Reply::Says("0\n".into()),
    );
    let script = engine(base, St::Running, St::Running, &[true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    let lines = script.lines();
    let ready = crate::apply::tests::position(&lines, PROBE);
    let chown = crate::apply::tests::position(
        &lines,
        &format!("podman exec -u root {WS} chown agent:agent /home/agent/.cache"),
    );
    let chmod = crate::apply::tests::position(
        &lines,
        &format!("podman exec -u agent {WS} chmod 2775 /home/agent/.cache"),
    );
    assert!(ready < chown && chown + 1 == chmod, "{lines:?}");
    assert!(
        !lines
            .iter()
            .any(|l| l.contains("chown agent:agent /work/node_modules"))
    );
    assert!(r.out.contains("/home/agent/.cache"), "{}", r.out);
}

#[test]
fn up_reports_a_failing_chown_with_what_was_started_and_what_was_not() {
    let m = applied();
    let base = Script::new()
        .on(
            &["exec", "-u", "root", WS, "stat"],
            Reply::Says("0\n".into()),
        )
        .on(
            &["exec", "-u", "root", WS, "chown"],
            Reply::Fails("chown: Operation not permitted".into()),
        );
    let script = engine(base, St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(r.err.contains("was not fully started"), "{}", r.err);
    assert!(r.err.contains("hand the volumes to `agent`"), "{}", r.err);
    assert!(r.err.contains("Operation not permitted"), "{}", r.err);
    let failed = r.err.find("failed:").expect(&r.err);
    assert!(r.err[..failed].contains("runner"), "{}", r.err);
}

#[test]
fn up_leaves_the_applied_policy_file_and_the_record_alone() {
    let m = applied();
    let policy = env_dir(&m).join("egress/policy.toml");
    let (policy_before, record_before) = (
        std::fs::read_to_string(&policy).unwrap(),
        std::fs::read_to_string(env_dir(&m).join("applied.json")).unwrap(),
    );
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[false, true]);
    assert_eq!(up(&m, &script).code, 0);
    assert_eq!(std::fs::read_to_string(&policy).unwrap(), policy_before);
    assert_eq!(
        std::fs::read_to_string(env_dir(&m).join("applied.json")).unwrap(),
        record_before
    );
    assert!(!env_dir(&m).join("plan.json").exists());
}

#[test]
fn up_with_everything_running_does_nothing_and_exits_zero() {
    let m = applied();
    let script = engine(Script::new(), St::Running, St::Running, &[true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(acted(&script), Vec::<String>::new());
    assert!(r.out.contains("already running"), "{}", r.out);
    assert!(!r.out.contains("Started"), "{}", r.out);
}

#[test]
fn up_with_the_proxy_running_starts_only_the_workspace_and_the_runner() {
    let m = applied();
    let script = engine(Script::new(), St::Running, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(
        acted(&script),
        [format!("podman start {WS}"), START_RUNNER.to_owned()]
    );
    assert!(r.out.contains(WS) && !r.out.contains(&format!("started {PROXY}")));
}

#[test]
fn up_with_both_running_but_no_runner_socket_starts_only_the_runner() {
    let m = applied();
    let script = engine(Script::new(), St::Running, St::Running, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(acted(&script), [START_RUNNER.to_owned()]);
}

#[test]
fn up_waits_for_the_runner_and_fails_after_ten_seconds() {
    let m = applied();
    let script = engine(Script::new(), St::Running, St::Running, &[false]);
    let r = up(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("runner"), "{}", r.err);
    assert!(r.err.contains("10 seconds"), "{}", r.err);
}

#[test]
fn up_for_an_environment_never_applied_is_refused_and_asks_nothing() {
    let m = fixture();
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("never applied"), "{}", r.err);
    assert!(
        r.err.contains("envctl plan proj") && r.err.contains("envctl apply proj"),
        "{}",
        r.err
    );
    assert_eq!(script.lines(), Vec::<String>::new());
    assert_eq!(r.out, "");
}

#[test]
fn up_refuses_a_resolved_path_that_moved_and_starts_nothing() {
    let m = applied();
    std::fs::write(m.home.join("cfg/other.conf"), "x").unwrap();
    set_env(&m, &full_default().replace("app.conf", "other.conf"));
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(r.err.contains("a path changed since apply"), "{}", r.err);
    assert!(r.err.contains("envctl plan proj"), "{}", r.err);
    assert!(r.err.contains("other.conf"), "{}", r.err);
    assert_eq!(acted(&script), Vec::<String>::new());
}

#[test]
fn up_refuses_a_mount_added_or_removed_since_apply() {
    let m = applied();
    // One mount less.
    let fewer = full_default().replace(
        "  { host = \"~/cfg/app.conf\", at = \"/work/app.conf\", mode = \"ro\" },\n",
        "",
    );
    set_env(&m, &fewer);
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(r.err.contains("a path changed since apply"), "{}", r.err);
    assert!(r.err.contains("/work/app.conf"), "{}", r.err);
    assert_eq!(acted(&script), Vec::<String>::new());
}

#[test]
fn up_warns_about_an_edited_allow_list_and_starts_what_was_applied() {
    let m = applied();
    set_env(
        &m,
        &full(r#""registry.npmjs.org", "pypi.org""#, VOLUMES, ""),
    );
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(r.err.contains("warning"), "{}", r.err);
    assert!(r.err.contains("pypi.org"), "{}", r.err);
    assert!(
        r.err.contains("changed since apply, not applied yet"),
        "{}",
        r.err
    );
    assert!(r.err.contains("envctl plan proj"), "{}", r.err);
    assert_eq!(
        acted(&script),
        [
            format!("podman start {PROXY}"),
            format!("podman start {WS}"),
            START_RUNNER.to_owned()
        ]
    );
    // The proxy reads the applied list, not the new one.
    let policy = std::fs::read_to_string(env_dir(&m).join("egress/policy.toml")).unwrap();
    assert!(!policy.contains("pypi.org"), "{policy}");
}

#[test]
fn up_warns_about_a_changed_kex_and_still_starts() {
    let m = applied();
    set_env(
        &m,
        &full(
            r#""registry.npmjs.org""#,
            VOLUMES,
            "[ssh]\nkex = \"pq-preferred\"",
        ),
    );
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(r.err.contains("kex"), "{}", r.err);
    assert_eq!(acted(&script).len(), 3);
}

#[test]
fn up_warns_about_a_folder_that_lost_group_write_and_never_changes_a_mode() {
    use std::os::unix::fs::PermissionsExt;
    let m = applied();
    let code = m.home.join("code");
    std::fs::set_permissions(&code, std::fs::Permissions::from_mode(0o755)).unwrap();
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(r.err.contains("warning"), "{}", r.err);
    assert!(r.err.contains(&code.display().to_string()), "{}", r.err);
    assert!(r.err.contains("group write"), "{}", r.err);
    assert!(r.err.contains("/work"), "{}", r.err);
    assert!(r.err.contains("envctl plan proj"), "{}", r.err);
    assert_eq!(crate::apply::tests::mode(&code), 0o755);
    // It still starts what was applied.
    assert!(acted(&script).contains(&format!("podman start {WS}")));
}

#[test]
fn up_without_changes_prints_no_warning() {
    let m = applied();
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[false, true]);
    assert_eq!(up(&m, &script).err, "");
}

#[test]
fn up_refuses_a_redacted_file_that_cannot_be_read_before_starting_anything() {
    let m = applied();
    write_env(&m, "PORT=1\nthis line is not an assignment hunter2\n");
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(r.err.contains(".env"), "{}", r.err);
    assert!(!r.err.contains("hunter2"), "{}", r.err);
    assert_eq!(acted(&script), Vec::<String>::new());
}

#[test]
fn a_redacted_file_that_goes_bad_after_the_proxy_started_stops_before_the_workspace() {
    let m = applied();
    let path = m.home.join("code/.env");
    let base = Script::new().hook(&["start", PROXY], move || {
        std::fs::write(&path, "PORT=1\nthis line is not an assignment hunter2\n").unwrap();
    });
    let script = engine(base, St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(!r.err.contains("hunter2"), "{}", r.err);
    assert_eq!(acted(&script), [format!("podman start {PROXY}")]);
    // What was started, and what was not.
    let started = r.err.find("started:").expect(&r.err);
    let failed = r.err.find("failed:").expect(&r.err);
    let not_started = r.err.find("not started:").expect(&r.err);
    assert!(started < failed && failed < not_started, "{}", r.err);
    assert!(r.err[started..failed].contains("proxy"), "{}", r.err);
    assert!(r.err[not_started..].contains("workspace"), "{}", r.err);
    assert!(r.err[not_started..].contains("runner"), "{}", r.err);
}

#[test]
fn up_refuses_a_missing_container_naming_it_and_starts_nothing() {
    for (proxy, ws, gone) in [
        (St::Stopped, St::Missing, WS),
        (St::Missing, St::Stopped, PROXY),
    ] {
        let m = applied();
        let script = engine(Script::new(), proxy, ws, &[false, true]);
        let r = up(&m, &script);
        assert_eq!(r.code, 1, "{}", r.out);
        assert!(r.err.contains(gone), "{}", r.err);
        assert!(
            r.err.contains("envctl plan proj") && r.err.contains("envctl apply proj"),
            "{}",
            r.err
        );
        assert_eq!(acted(&script), Vec::<String>::new(), "{gone}");
    }
}

#[test]
fn up_refuses_a_container_that_is_not_ours_and_starts_nothing() {
    let m = applied();
    let base = Script::new().on(
        &["container", "inspect", "--format", "json", WS],
        Reply::Says(foreign_json("container")),
    );
    let script = engine(base, St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(r.err.contains("labels"), "{}", r.err);
    assert!(r.err.contains(WS), "{}", r.err);
    assert_eq!(acted(&script), Vec::<String>::new());
}

#[test]
fn up_refuses_when_the_lock_is_held() {
    let m = applied();
    let uid = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&m.home).unwrap());
    let _held = crate::store::open(&state_dir(&m), "proj", uid).unwrap();
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 1);
    assert!(
        r.err.contains("is working on environment `proj`"),
        "{}",
        r.err
    );
    assert_eq!(script.lines(), Vec::<String>::new());
}

#[test]
fn up_with_a_mistyped_name_creates_nothing() {
    let m = applied();
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[false, true]);
    let r = go(&m, &script, &["up", "typo"]);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("typo.toml"), "{}", r.err);
    assert!(!state_dir(&m).join("typo").exists());
    assert_eq!(script.lines(), Vec::<String>::new());
}

#[test]
fn a_failure_mid_start_says_what_was_started_and_what_was_not() {
    let m = applied();
    let base = Script::new().on(
        &["start", WS],
        Reply::Fails("Error: crun: cannot start".into()),
    );
    let script = engine(base, St::Stopped, St::Stopped, &[false, true]);
    let r = up(&m, &script);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(
        acted(&script),
        [
            format!("podman start {PROXY}"),
            format!("podman start {WS}")
        ]
    );
    assert!(r.err.contains("cannot start"), "{}", r.err);
    assert!(r.err.contains(&format!("podman start {WS}")), "{}", r.err);
    let started = r.err.find("started:").expect(&r.err);
    let failed = r.err.find("failed:").expect(&r.err);
    let not_started = r.err.find("not started:").expect(&r.err);
    assert!(r.err[started..failed].contains("proxy"), "{}", r.err);
    assert!(
        r.err[failed..not_started].contains("workspace"),
        "{}",
        r.err
    );
    assert!(r.err[not_started..].contains("runner"), "{}", r.err);
}

#[test]
fn a_podman_that_does_not_answer_refuses_before_starting_anything() {
    let m = applied();
    let script = Script::new();
    let r = up(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("podman"), "{}", r.err);
    assert_eq!(acted(&script), Vec::<String>::new());
}

// ---- down ----

#[test]
fn down_stops_the_workspace_and_then_the_proxy() {
    let m = applied();
    let script = engine(Script::new(), St::Running, St::Running, &[true]);
    let r = down(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(r.err, "");
    let mut expected = Vec::new();
    expected.extend(exists_and_inspect(PROXY));
    expected.extend(exists_and_inspect(WS));
    expected.extend([
        format!("podman stop -t 10 {WS}"),
        format!("podman stop -t 10 {PROXY}"),
    ]);
    assert_eq!(script.lines(), expected);
    assert!(r.out.contains("Stopped environment `proj`"), "{}", r.out);
    let (ws, proxy) = (r.out.find("workspace"), r.out.find("proxy"));
    assert!(ws.is_some() && proxy.is_some() && ws < proxy, "{}", r.out);
}

#[test]
fn down_keeps_the_volumes_the_keys_and_the_record() {
    let m = applied();
    let record = std::fs::read_to_string(env_dir(&m).join("applied.json")).unwrap();
    let script = engine(Script::new(), St::Running, St::Running, &[true]);
    assert_eq!(down(&m, &script).code, 0);
    assert_eq!(
        acted(&script),
        [
            format!("podman stop -t 10 {WS}"),
            format!("podman stop -t 10 {PROXY}")
        ]
    );
    assert_eq!(
        std::fs::read_to_string(env_dir(&m).join("applied.json")).unwrap(),
        record
    );
    assert!(env_dir(&m).join("id_ed25519").exists());
}

#[test]
fn down_when_already_stopped_says_so_and_exits_zero() {
    let m = applied();
    let script = engine(Script::new(), St::Stopped, St::Stopped, &[]);
    let r = down(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(acted(&script), Vec::<String>::new());
    assert!(r.out.contains("already stopped"), "{}", r.out);
}

#[test]
fn down_with_only_the_proxy_running_stops_only_it() {
    let m = applied();
    let script = engine(Script::new(), St::Running, St::Stopped, &[]);
    assert_eq!(down(&m, &script).code, 0);
    assert_eq!(acted(&script), [format!("podman stop -t 10 {PROXY}")]);
}

#[test]
fn down_reports_a_missing_container_and_is_not_an_error() {
    let m = applied();
    let script = engine(Script::new(), St::Running, St::Missing, &[]);
    let r = down(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(acted(&script), [format!("podman stop -t 10 {PROXY}")]);
    assert!(r.out.contains(WS), "{}", r.out);
    assert!(r.out.contains("does not exist"), "{}", r.out);

    let script = engine(Script::new(), St::Missing, St::Missing, &[]);
    let r = down(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(acted(&script), Vec::<String>::new());
    assert!(r.out.contains(PROXY) && r.out.contains(WS), "{}", r.out);
}

#[test]
fn down_refuses_a_container_that_is_not_ours_and_stops_nothing() {
    let m = applied();
    let base = Script::new().on(
        &["container", "inspect", "--format", "json", PROXY],
        Reply::Says(foreign_json("container")),
    );
    let script = engine(base, St::Running, St::Running, &[true]);
    let r = down(&m, &script);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(
        r.err.contains("labels") && r.err.contains(PROXY),
        "{}",
        r.err
    );
    assert_eq!(acted(&script), Vec::<String>::new());
}

#[test]
fn down_for_an_environment_never_applied_is_refused() {
    let m = fixture();
    let script = engine(Script::new(), St::Running, St::Running, &[true]);
    let r = down(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("never applied"), "{}", r.err);
    assert_eq!(script.lines(), Vec::<String>::new());
}

#[test]
fn down_still_stops_an_environment_whose_file_was_deleted() {
    let m = applied();
    std::fs::remove_file(m.home.join(".config/envctl/environments/proj.toml")).unwrap();
    let script = engine(Script::new(), St::Running, St::Running, &[true]);
    let r = down(&m, &script);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(
        acted(&script),
        [
            format!("podman stop -t 10 {WS}"),
            format!("podman stop -t 10 {PROXY}")
        ]
    );
    // `up` cannot: it needs the file.
    let r = up(&m, &engine(Script::new(), St::Stopped, St::Stopped, &[]));
    assert_eq!(r.code, 1);
    assert!(r.err.contains("proj.toml"), "{}", r.err);
}

#[test]
fn down_with_neither_a_file_nor_a_record_creates_nothing() {
    let m = applied();
    let script = engine(Script::new(), St::Running, St::Running, &[true]);
    let r = go(&m, &script, &["down", "typo"]);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("typo"), "{}", r.err);
    assert!(!state_dir(&m).join("typo").exists());
    assert_eq!(script.lines(), Vec::<String>::new());
}

#[test]
fn down_refuses_when_the_lock_is_held() {
    let m = applied();
    let uid = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&m.home).unwrap());
    let _held = crate::store::open(&state_dir(&m), "proj", uid).unwrap();
    let script = engine(Script::new(), St::Running, St::Running, &[true]);
    let r = down(&m, &script);
    assert_eq!(r.code, 1);
    assert!(
        r.err.contains("is working on environment `proj`"),
        "{}",
        r.err
    );
    assert_eq!(script.lines(), Vec::<String>::new());
}

#[test]
fn a_failure_while_stopping_says_what_was_stopped_and_what_was_not() {
    let m = applied();
    let base = Script::new().on(
        &["stop", "-t", "10", PROXY],
        Reply::Fails("Error: busy".into()),
    );
    let script = engine(base, St::Running, St::Running, &[true]);
    let r = down(&m, &script);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(r.err.contains("busy"), "{}", r.err);
    let done = r.err.find("done:").expect(&r.err);
    let failed = r.err.find("failed:").expect(&r.err);
    assert!(r.err[done..failed].contains("workspace"), "{}", r.err);
    assert!(r.err[failed..].contains("proxy"), "{}", r.err);

    let base = Script::new().on(
        &["stop", "-t", "10", WS],
        Reply::Fails("Error: busy".into()),
    );
    let script = engine(base, St::Running, St::Running, &[true]);
    let r = down(&m, &script);
    assert_eq!(r.code, 1);
    // The proxy is left running, because the workspace is not stopped.
    assert_eq!(acted(&script), [format!("podman stop -t 10 {WS}")]);
    let not_done = r.err.find("not done:").expect(&r.err);
    assert!(r.err[not_done..].contains("proxy"), "{}", r.err);
}

#[test]
fn down_with_the_podman_not_answering_stops_nothing() {
    let m = applied();
    let script = Script::new();
    let r = down(&m, &script);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("podman"), "{}", r.err);
    assert_eq!(acted(&script), Vec::<String>::new());
}

#[test]
fn a_record_without_source_is_refused_by_up_and_down_and_nothing_is_asked() {
    let m = applied();
    let path = env_dir(&m).join("applied.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("source");
    std::fs::write(&path, v.to_string()).unwrap();
    for args in [&["up", "proj"], &["down", "proj"]] {
        let script = engine(Script::new(), St::Running, St::Running, &[true]);
        let r = go(&m, &script, args);
        assert_eq!(r.code, 1, "{args:?}: {}", r.out);
        assert!(r.err.contains("source"), "{args:?}: {}", r.err);
        assert!(r.err.contains("envctl plan proj"), "{args:?}: {}", r.err);
        assert_eq!(script.lines(), Vec::<String>::new(), "{args:?}");
    }
}

//! `envctl status` against a fake engine (`Script`) and a temporary home.

use crate::apply::tests::{applied, env_dir, fixture, plan, set_env, state_dir};
use crate::desired::Applied;
use crate::testutil::{Machine, Ran, Reply, Script, go, machine, sample_applied};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

const PS_ALL: &str = "podman ps -a --filter label=envctl.managed=1 --format json";
const PS_PROJ: &str = "podman ps -a --filter label=envctl.env=proj --format json";

/// One entry of `podman ps -a --format json`, with the fields Podman 5
/// prints (there were no containers on the machine this was written on, so
/// the field names are Podman's documented ones: `Names`, `State`,
/// `Labels`, `Id`, `Image`...).
fn ps_item(env: &str, role: &str, state: &str) -> Value {
    let name = format!("envctl-{env}-{role}");
    json!({
        "AutoRemove": false,
        "Command": ["sleep", "infinity"],
        "CreatedAt": "3 minutes ago",
        "CIDFile": "",
        "Exited": state != "running",
        "ExitedAt": -62_135_596_800_i64,
        "ExitCode": 0,
        "ExposedPorts": null,
        "Id": "9f3b1c6c2a0e4d5f8b7a6c5d4e3f2a1b0c9d8e7f6a5b4c3d2e1f0a9b8c7d6e5f",
        "Image": "localhost/envctl-workspace:dev",
        "ImageID": "0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9",
        "IsInfra": false,
        "Labels": {"envctl.env": env, "envctl.managed": "1"},
        "Mounts": [],
        "Names": [name],
        "Namespaces": {},
        "Networks": [format!("envctl-{env}-int")],
        "Pid": if state == "running" { 4242 } else { 0 },
        "Pod": "",
        "PodName": "",
        "Ports": null,
        "Restarts": 0,
        "Size": null,
        "StartedAt": 1_700_000_000_i64,
        "State": state,
        "Status": if state == "running" { "Up 3 minutes" } else { "Exited (0) 1 minute ago" },
        "Created": 1_700_000_000_i64
    })
}

fn ps_json(items: &[Value]) -> String {
    serde_json::to_string(items).unwrap()
}

/// A Podman that answers `ps` with these containers.
fn podman_with(items: &[Value]) -> Script {
    Script::new().on(&["ps"], Reply::Says(ps_json(items)))
}

fn status(m: &Machine, script: &Script, args: &[&str]) -> Ran {
    let mut all = vec!["status"];
    all.extend_from_slice(args);
    go(m, script, &all)
}

fn json_of(r: &Ran) -> Value {
    serde_json::from_str(&r.out).unwrap_or_else(|e| panic!("{e}: {}", r.out))
}

fn env_of<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == name)
        .unwrap_or_else(|| panic!("no `{name}` in {v}"))
}

fn names_of(v: &Value) -> Vec<String> {
    v["environments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_owned())
        .collect()
}

fn env_file(m: &Machine, name: &str) -> PathBuf {
    m.home
        .join(".config/envctl/environments")
        .join(format!("{name}.toml"))
}

fn add_env(m: &Machine, name: &str) {
    std::fs::write(
        env_file(m, name),
        format!("envctl = 1\nname = \"{name}\"\n"),
    )
    .unwrap();
}

/// A record of `name`, made by hand, with this source text.
fn record_by_hand(m: &Machine, name: &str, source: &str) {
    let mut record = sample_applied();
    record.desired.name = name.into();
    record.desired.ssh.alias = format!("envctl-{name}");
    record.source = source.into();
    write_record_json(m, name, &serde_json::to_vec(&record).unwrap());
}

fn write_record_json(m: &Machine, name: &str, bytes: &[u8]) {
    let state = state_dir(m);
    for dir in [state.parent().unwrap().to_path_buf(), state.clone()] {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let dir = state.join(name);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    std::fs::write(dir.join("applied.json"), bytes).unwrap();
}

/// Every file under `dir` with its bytes, mode and modification time, and
/// every folder with its mode.
fn tree(dir: &Path) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let key = path.strip_prefix(dir).unwrap().display().to_string();
            let mode = meta.permissions().mode();
            if meta.is_dir() {
                found.insert(key, format!("dir {mode:o}"));
                todo.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap_or_default();
                found.insert(
                    key,
                    format!("{mode:o} {:?} {bytes:?}", meta.modified().unwrap()),
                );
            }
        }
    }
    found
}

// ---- the record keeps the file's text ----

#[test]
fn a_record_without_source_is_an_error_for_that_environment_only() {
    let m = applied();
    record_by_hand(&m, "other", "envctl = 1\nname = \"other\"\n");
    add_env(&m, "other");
    let path = env_dir(&m).join("applied.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("source");
    std::fs::write(&path, v.to_string()).unwrap();

    let r = status(&m, &podman_with(&[]), &["--json"]);
    assert_eq!(r.code, 1, "{}", r.err);
    let v = json_of(&r);
    let proj = env_of(&v, "proj");
    let error = proj["error"].as_str().unwrap();
    assert!(error.contains("source"), "{error}");
    assert!(error.contains("envctl plan proj"), "{error}");
    assert!(error.contains("envctl apply proj"), "{error}");
    let other = env_of(&v, "other");
    assert!(other.get("error").is_none(), "{other}");
    assert_eq!(other["applied"], true);
}

// ---- file ----

#[test]
fn file_is_unchanged_changed_missing_or_not_applied() {
    let m = applied();
    let script = podman_with(&[]);
    let file = |m: &Machine| {
        let r = status(m, &script, &["proj", "--json"]);
        assert_eq!(r.code, 0, "{}", r.err);
        let v = json_of(&r);
        assert_eq!(names_of(&v), ["proj"]);
        env_of(&v, "proj").clone()
    };

    let e = file(&m);
    assert_eq!(e["file"], "unchanged");
    assert_eq!(e["applied"], true);
    assert_eq!(e["ssh_alias"], "envctl-proj");

    // By content, not by date: the same bytes written again are unchanged.
    let text = std::fs::read_to_string(env_file(&m, "proj")).unwrap();
    std::fs::write(env_file(&m, "proj"), &text).unwrap();
    assert_eq!(file(&m)["file"], "unchanged");

    // A comment is a change of the file.
    set_env(&m, &format!("{text}# a comment\n"));
    assert_eq!(file(&m)["file"], "changed");
    // And back.
    set_env(&m, &text);
    assert_eq!(file(&m)["file"], "unchanged");

    std::fs::remove_file(env_file(&m, "proj")).unwrap();
    let e = file(&m);
    assert_eq!(e["file"], "missing");
    assert_eq!(e["applied"], true);
    assert_eq!(e["ssh_alias"], "envctl-proj");

    let m = fixture();
    let e = file(&m);
    assert_eq!(e["file"], "not_applied");
    assert_eq!(e["applied"], false);
    assert!(e.get("ssh_alias").is_none(), "{e}");
}

#[test]
fn a_waiting_plan_is_reported() {
    let m = applied();
    let script = podman_with(&[]);
    let v = json_of(&status(&m, &script, &["--json"]));
    assert_eq!(env_of(&v, "proj")["plan_waiting"], false);

    // A change, and a plan for it.
    let text = std::fs::read_to_string(env_file(&m, "proj")).unwrap();
    set_env(&m, &text.replace("registry.npmjs.org", "pypi.org"));
    plan(&m);
    assert!(env_dir(&m).join("plan.json").exists());
    let v = json_of(&status(&m, &script, &["--json"]));
    assert_eq!(env_of(&v, "proj")["plan_waiting"], true);
    assert_eq!(env_of(&v, "proj")["file"], "changed");

    // Also before the first apply.
    let m = fixture();
    plan(&m);
    let v = json_of(&status(&m, &script, &["--json"]));
    let e = env_of(&v, "proj");
    assert_eq!(e["plan_waiting"], true);
    assert_eq!(e["applied"], false);
}

// ---- running ----

#[test]
fn each_container_is_running_stopped_or_missing() {
    let m = applied();
    let both = podman_with(&[
        ps_item("proj", "proxy", "running"),
        ps_item("proj", "ws", "running"),
    ]);
    let r = status(&m, &both, &["--json"]);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(both.lines(), [PS_ALL]);
    let v = json_of(&r);
    let e = env_of(&v, "proj");
    assert_eq!(e["running"], true);
    assert_eq!(
        e["containers"],
        json!({"proxy": "running", "workspace": "running"})
    );

    let mixed = podman_with(&[
        ps_item("proj", "proxy", "running"),
        ps_item("proj", "ws", "exited"),
    ]);
    let v = json_of(&status(&m, &mixed, &["--json"]));
    let e = env_of(&v, "proj");
    assert_eq!(e["running"], false);
    assert_eq!(
        e["containers"],
        json!({"proxy": "running", "workspace": "stopped"})
    );

    let one = podman_with(&[ps_item("proj", "ws", "running")]);
    let v = json_of(&status(&m, &one, &["--json"]));
    let e = env_of(&v, "proj");
    assert_eq!(e["running"], false);
    assert_eq!(
        e["containers"],
        json!({"proxy": "missing", "workspace": "running"})
    );

    let none = podman_with(&[]);
    let v = json_of(&status(&m, &none, &["--json"]));
    assert_eq!(
        env_of(&v, "proj")["containers"],
        json!({"proxy": "missing", "workspace": "missing"})
    );
    assert_eq!(v["warnings"], json!([]));
}

#[test]
fn another_environments_containers_are_not_this_ones() {
    let m = applied();
    let script = podman_with(&[
        ps_item("other", "proxy", "running"),
        ps_item("other", "ws", "running"),
    ]);
    let v = json_of(&status(&m, &script, &["--json"]));
    assert_eq!(env_of(&v, "proj")["running"], false);
}

#[test]
fn one_environment_asks_for_its_own_containers_only() {
    let m = applied();
    let script = podman_with(&[
        ps_item("proj", "proxy", "running"),
        ps_item("proj", "ws", "running"),
    ]);
    let r = status(&m, &script, &["proj", "--json"]);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(script.lines(), [PS_PROJ]);
    assert_eq!(env_of(&json_of(&r), "proj")["running"], true);
}

#[test]
fn podman_not_answering_is_unknown_with_one_warning_and_exit_zero() {
    let m = applied();
    add_env(&m, "other");
    for script in [
        Script::new(),
        Script::new().on(&["ps"], Reply::Fails("Cannot connect to Podman".into())),
        Script::new().on(&["ps"], Reply::Says("not json".into())),
        Script::new().on(&["ps"], Reply::Says(r#"[{"Names": 7}]"#.into())),
    ] {
        let r = status(&m, &script, &["--json"]);
        assert_eq!(r.code, 0, "{}", r.err);
        let v = json_of(&r);
        assert_eq!(names_of(&v), ["other", "proj"]);
        for name in ["other", "proj"] {
            let e = env_of(&v, name);
            assert_eq!(e["running"], Value::Null, "{e}");
            assert_eq!(
                e["containers"],
                json!({"proxy": "unknown", "workspace": "unknown"})
            );
        }
        let warnings = v["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0]["message"]
                .as_str()
                .unwrap()
                .contains("podman ps"),
            "{warnings:?}"
        );
    }
    // In text: the warning on stderr, and `unknown` in the block.
    let r = status(&m, &Script::new(), &[]);
    assert_eq!(r.code, 0);
    assert!(r.err.contains("warning"), "{}", r.err);
    assert_eq!(r.err.matches("warning").count(), 1, "{}", r.err);
    assert!(r.out.contains("unknown"), "{}", r.out);
}

// ---- which environments ----

#[test]
fn all_environments_are_the_files_and_the_records_sorted() {
    let m = applied();
    add_env(&m, "zeta");
    add_env(&m, "alpha");
    // A record whose file was deleted, and a state folder that holds none.
    record_by_hand(&m, "mid", "envctl = 1\nname = \"mid\"\n");
    std::fs::create_dir(state_dir(&m).join("no-record")).unwrap();
    std::fs::write(state_dir(&m).join("ssh_config"), "x").unwrap();
    let r = status(&m, &podman_with(&[]), &["--json"]);
    assert_eq!(r.code, 0, "{}", r.err);
    let v = json_of(&r);
    assert_eq!(names_of(&v), ["alpha", "mid", "proj", "zeta"]);
    assert_eq!(env_of(&v, "alpha")["file"], "not_applied");
    assert_eq!(env_of(&v, "mid")["file"], "missing");
    assert_eq!(env_of(&v, "mid")["applied"], true);
    assert_eq!(env_of(&v, "proj")["file"], "unchanged");
    assert_eq!(env_of(&v, "zeta")["applied"], false);
}

#[test]
fn a_file_name_that_is_not_a_valid_name_is_warned_about_and_skipped() {
    let m = applied();
    for bad in ["Bad_Name", "has space", "-lead"] {
        std::fs::write(env_file(&m, bad), "envctl = 1\n").unwrap();
    }
    std::fs::write(env_file(&m, "notes").with_extension("txt"), "x").unwrap();
    let r = status(&m, &podman_with(&[]), &["--json"]);
    assert_eq!(r.code, 0, "{}", r.err);
    let v = json_of(&r);
    assert_eq!(names_of(&v), ["proj"]);
    let text = v["warnings"].to_string();
    for bad in ["Bad_Name", "has space", "-lead"] {
        assert!(text.contains(bad), "{bad}: {text}");
    }
    assert!(!text.contains("notes"), "{text}");
}

#[test]
fn a_state_folder_with_a_record_under_a_bad_name_is_warned_about_and_skipped() {
    let m = applied();
    let dir = state_dir(&m).join("Bad Name");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(dir.join("applied.json"), "{}").unwrap();
    let r = status(&m, &podman_with(&[]), &["--json"]);
    assert_eq!(r.code, 0, "{}", r.err);
    let v = json_of(&r);
    assert_eq!(names_of(&v), ["proj"]);
    assert!(v["warnings"].to_string().contains("Bad Name"), "{v}");
}

#[test]
fn a_name_that_is_neither_a_file_nor_a_record_is_refused() {
    let m = applied();
    let before = tree(&state_dir(&m));
    let script = podman_with(&[]);
    let r = status(&m, &script, &["typo"]);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("typo"), "{}", r.err);
    assert_eq!(tree(&state_dir(&m)), before);
    assert_eq!(script.lines(), Vec::<String>::new());
    let r = status(&m, &script, &["Bad_Name"]);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("Bad_Name"), "{}", r.err);
}

#[test]
fn no_environments_at_all() {
    let m = machine("x.txt", "nothing");
    let r = status(&m, &Script::new(), &["--json"]);
    assert_eq!(r.code, 0, "{}", r.err);
    let v = json_of(&r);
    assert_eq!(v["environments"], json!([]));
    assert_eq!(v["warnings"], json!([]));
    let r = status(&m, &Script::new(), &[]);
    assert_eq!(r.code, 0);
    assert!(r.out.contains("No environments"), "{}", r.out);
}

// ---- errors ----

#[test]
fn a_broken_record_is_an_error_for_that_environment_only_and_the_exit_is_one() {
    let m = applied();
    add_env(&m, "other");
    write_record_json(&m, "other", b"garbage");
    let r = status(&m, &podman_with(&[]), &["--json"]);
    assert_eq!(r.code, 1, "{}", r.err);
    let v = json_of(&r);
    let other = env_of(&v, "other");
    assert!(
        other["error"].as_str().unwrap().contains("applied.json"),
        "{other}"
    );
    assert_eq!(other["file"], Value::Null);
    let proj = env_of(&v, "proj");
    assert!(proj.get("error").is_none(), "{proj}");
    assert_eq!(proj["file"], "unchanged");

    // In text, the block says so too.
    let r = status(&m, &podman_with(&[]), &[]);
    assert_eq!(r.code, 1);
    assert!(r.out.contains("error:"), "{}", r.out);
    assert!(r.out.contains("proj"), "{}", r.out);

    // One environment asked for: its error is its exit.
    let r = status(&m, &podman_with(&[]), &["other"]);
    assert_eq!(r.code, 1);
    let r = status(&m, &podman_with(&[]), &["proj"]);
    assert_eq!(r.code, 0, "{}", r.err);
}

#[test]
fn a_record_of_another_environment_or_schema_is_an_error_too() {
    let m = applied();
    let mut other = sample_applied();
    other.desired.name = "not-proj".into();
    write_record_json(&m, "proj", &serde_json::to_vec(&other).unwrap());
    let r = status(&m, &podman_with(&[]), &["proj", "--json"]);
    assert_eq!(r.code, 1);
    let v = json_of(&r);
    assert!(
        env_of(&v, "proj")["error"]
            .as_str()
            .unwrap()
            .contains("not-proj"),
        "{v}"
    );
}

#[test]
fn an_environment_file_that_cannot_be_read_is_an_error_for_it() {
    let m = applied();
    std::fs::set_permissions(env_file(&m, "proj"), std::fs::Permissions::from_mode(0o666)).unwrap();
    let r = status(&m, &podman_with(&[]), &["--json"]);
    assert_eq!(r.code, 1, "{}", r.err);
    let v = json_of(&r);
    assert!(
        env_of(&v, "proj")["error"]
            .as_str()
            .unwrap()
            .contains("proj.toml"),
        "{v}"
    );
}

#[test]
fn a_state_folder_others_can_write_is_refused() {
    let m = applied();
    std::fs::set_permissions(state_dir(&m), std::fs::Permissions::from_mode(0o777)).unwrap();
    let r = status(&m, &podman_with(&[]), &[]);
    assert_eq!(r.code, 1);
    assert!(r.err.contains("state folder"), "{}", r.err);
    assert_eq!(r.out, "");
}

// ---- docker ----

#[test]
fn a_docker_environment_says_it_is_not_supported_until_phase_five() {
    let m = applied();
    std::fs::write(
        env_file(&m, "dock"),
        "envctl = 1\nname = \"dock\"\nengine = \"docker\"\n",
    )
    .unwrap();
    let r = status(&m, &podman_with(&[]), &[]);
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(
        r.out
            .contains("engine: docker (not supported until phase 5)"),
        "{}",
        r.out
    );
    assert_eq!(
        r.out.matches("not supported until phase 5").count(),
        1,
        "{}",
        r.out
    );
    let v = json_of(&status(&m, &podman_with(&[]), &["--json"]));
    assert_eq!(env_of(&v, "dock")["engine"], "docker");
    assert_eq!(env_of(&v, "proj")["engine"], "podman");
}

// ---- output ----

#[test]
fn json_has_the_documented_fields() {
    let m = applied();
    let script = podman_with(&[
        ps_item("proj", "proxy", "running"),
        ps_item("proj", "ws", "running"),
    ]);
    let r = status(&m, &script, &["--json"]);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(r.err, "");
    assert_eq!(r.out.matches('\n').count(), 1, "one line: {}", r.out);
    let v = json_of(&r);
    assert_eq!(v["schema"], 1);
    assert!(v["warnings"].is_array());
    let e = env_of(&v, "proj");
    let mut keys: Vec<&str> = e.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "applied",
            "containers",
            "engine",
            "file",
            "name",
            "plan_waiting",
            "running",
            "ssh_alias"
        ]
    );
    assert_eq!(e["applied"], true);
    assert_eq!(e["running"], true);
    assert_eq!(e["plan_waiting"], false);
    assert_eq!(e["file"], "unchanged");
    assert_eq!(e["ssh_alias"], "envctl-proj");
}

#[test]
fn the_text_is_one_block_per_environment() {
    let m = applied();
    add_env(&m, "zeta");
    let script = podman_with(&[
        ps_item("proj", "proxy", "running"),
        ps_item("proj", "ws", "exited"),
    ]);
    let r = status(&m, &script, &[]);
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(r.err, "");
    let proj = r.out.find("proj\n").expect(&r.out);
    let zeta = r.out.find("zeta\n").expect(&r.out);
    assert!(proj < zeta, "{}", r.out);
    let block = &r.out[proj..zeta];
    for line in [
        "applied: yes",
        "running: no",
        "proxy: running",
        "workspace: stopped",
        "plan waiting: no",
        "file: unchanged",
        "ssh: envctl-proj",
    ] {
        assert!(block.contains(line), "`{line}` in:\n{block}");
    }
    let rest = &r.out[zeta..];
    assert!(rest.contains("applied: no"), "{rest}");
    assert!(
        rest.contains("file: not_applied") || rest.contains("not applied"),
        "{rest}"
    );
    assert!(!rest.contains("ssh:"), "{rest}");
}

// ---- read-only ----

#[test]
fn status_writes_nothing_and_takes_no_lock() {
    let m = applied();
    add_env(&m, "zeta");
    record_by_hand(&m, "mid", "x");
    plan(&m);
    // The lock of `proj` is held: status does not need it.
    let uid = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&m.home).unwrap());
    let held = crate::store::open(&state_dir(&m), "proj", uid).unwrap();
    let after_open = tree(&m.home);
    for args in [&[][..], &["--json"], &["proj"], &["zeta", "--json"]] {
        let r = status(&m, &podman_with(&[]), args);
        assert_eq!(r.code, 0, "{args:?}: {}", r.err);
    }
    assert_eq!(tree(&m.home), after_open);
    drop(held);
    // Not applied environments get no state folder.
    assert!(!state_dir(&m).join("zeta").exists());
}

#[test]
fn status_only_asks_podman_to_list() {
    let m = applied();
    let script = podman_with(&[]);
    assert_eq!(status(&m, &script, &[]).code, 0);
    assert_eq!(script.lines(), [PS_ALL]);
}

#[test]
fn the_record_that_status_reads_is_the_one_apply_wrote() {
    let m = applied();
    let record: Applied =
        serde_json::from_slice(&std::fs::read(env_dir(&m).join("applied.json")).unwrap()).unwrap();
    assert_eq!(
        record.source,
        std::fs::read_to_string(env_file(&m, "proj")).unwrap()
    );
}

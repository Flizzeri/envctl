#![allow(clippy::unwrap_used, clippy::expect_used)]

use envctl_config::testing::FakeFs;
use envctl_config::{
    ConfigError, Environment, HostKind, Inputs, MountCheck, Platform, ToCreate, Validated, parse,
    validate,
};
use std::path::{Path, PathBuf};

fn env(mounts: &[&str]) -> Environment {
    let src = format!(
        "envctl = 1\nname = \"x\"\nmounts = [\n{}\n]\n",
        mounts.join(",\n")
    );
    parse(&src).unwrap_or_else(|e| panic!("test input must parse:\n{e}"))
}

fn inputs() -> Inputs {
    Inputs::new(
        Platform::Linux,
        "/envctl/config",
        "/envctl/state",
        "/envctl/ctl.sock",
        "/envctl/env.toml",
    )
    .with_home("/home/u")
    .with_engine_socket("/envctl/engine.sock")
}

/// A project folder with a secrets folder and a dotenv file.
fn fs() -> FakeFs {
    let mut fs = FakeFs::new();
    fs.dir("/home/u");
    fs.dir("/data/proj/secrets");
    fs.file("/data/proj/.env");
    fs.dir("/data/proj/src");
    fs.dir("/data/other");
    fs
}

fn ok(mounts: &[&str], fs: &FakeFs) -> Validated {
    validate(&env(mounts), &inputs(), fs).unwrap_or_else(|e| panic!("should validate, got:\n{e}"))
}

fn refused(mounts: &[&str], fs: &FakeFs) -> Vec<ConfigError> {
    validate(&env(mounts), &inputs(), fs)
        .expect_err("should be refused")
        .errors()
        .to_vec()
}

fn assert_one(errs: &[ConfigError], path: &str, needles: &[&str]) {
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].path(), path, "{}", errs[0]);
    assert!(errs[0].position().is_none());
    for n in needles {
        assert!(
            errs[0].message().contains(n),
            "{:?} lacks {n:?}",
            errs[0].message()
        );
    }
}

fn rw(host: &str, at: &str) -> String {
    format!(r#"{{ at = "{at}", mode = "rw", host = "{host}" }}"#)
}
fn ro(host: &str, at: &str) -> String {
    format!(r#"{{ at = "{at}", mode = "ro", host = "{host}" }}"#)
}
fn vol(at: &str) -> String {
    format!(r#"{{ at = "{at}", mode = "volume" }}"#)
}
fn hidden(at: &str) -> String {
    format!(r#"{{ at = "{at}", mode = "hidden" }}"#)
}
fn redacted(at: &str) -> String {
    format!(r#"{{ at = "{at}", mode = "redacted" }}"#)
}

fn run(mounts: &[String], fs: &FakeFs) -> Result<Validated, Vec<ConfigError>> {
    let refs: Vec<&str> = mounts.iter().map(String::as_str).collect();
    validate(&env(&refs), &inputs(), fs).map_err(|e| e.errors().to_vec())
}

// ---- A: inputs must be absolute ----

#[test]
fn a_relative_required_input_is_refused_and_every_bind_mount_with_it() {
    let bad = Inputs::new(
        Platform::Linux,
        "relative/config",
        "/envctl/state",
        "/envctl/ctl.sock",
        "/envctl/env.toml",
    )
    .with_home("/home/u");
    let e = env(&[&rw("/data/proj", "/work"), &vol("/data/v")]);
    let errs = validate(&e, &bad, &fs()).unwrap_err().errors().to_vec();
    assert_eq!(errs.len(), 2, "{errs:?}");
    assert_eq!(errs[0].path(), "inputs.config_dir");
    assert!(errs[0].message().contains("relative/config"));
    assert!(errs[0].message().contains("not an absolute path"));
    assert_eq!(errs[1].path(), "mounts[0].host");
    assert!(errs[1].message().contains("config_dir"));
}

#[test]
fn each_relative_input_is_named() {
    let bad = Inputs::new(
        Platform::Linux,
        "/envctl/config",
        "state",
        "ctl.sock",
        "env.toml",
    )
    .with_home("/home/u")
    .with_engine_socket("engine.sock")
    .with_xdg_runtime_dir("run");
    let e = env(&[]);
    let errs = validate(&e, &bad, &fs()).unwrap_err();
    let paths: Vec<&str> = errs.errors().iter().map(ConfigError::path).collect();
    assert_eq!(
        paths,
        [
            "inputs.state_dir",
            "inputs.control_socket",
            "inputs.env_file",
            "inputs.engine_socket",
            "inputs.xdg_runtime_dir"
        ]
    );
}

#[test]
fn a_relative_optional_input_is_refused_too() {
    let bad = inputs().with_xdg_runtime_dir("run/user");
    let e = env(&[&rw("/data/proj", "/work")]);
    let errs = validate(&e, &bad, &fs()).unwrap_err().errors().to_vec();
    assert_eq!(errs.len(), 2, "{errs:?}");
    assert_eq!(errs[0].path(), "inputs.xdg_runtime_dir");
    assert_eq!(errs[1].path(), "mounts[0].host");
}

// ---- B: where mounts may go ----

#[test]
fn mounts_outside_the_allowed_places_are_refused_with_the_list() {
    for at in [
        "/home/agent",
        "/home/claude/x",
        "/etc/x",
        "/tmp/x",
        "/opt",
        "/opt/envctl",
        "/opt/envctl/x",
        "/workspace",
        "/home",
    ] {
        let errs = refused(&[&vol(at)], &fs());
        assert_one(&errs, "mounts[0].at", &[at, "/work", "/home/agent", "/opt"]);
    }
}

#[test]
fn the_allowed_places_are_accepted_in_every_mode() {
    for at in [
        "/work",
        "/work/a",
        "/home/agent/.cache",
        "/mnt",
        "/srv",
        "/data",
        "/data/x",
        "/opt/tools",
    ] {
        ok(&[&vol(at)], &fs());
        ok(&[&rw("/data/proj", at)], &fs());
    }
}

#[test]
fn the_place_is_checked_for_hidden_and_redacted_too() {
    let errs = refused(&[&rw("/data/proj", "/work"), &hidden("/etc/x")], &fs());
    assert!(errs.iter().any(|e| e.path() == "mounts[1].at"), "{errs:?}");
}

// ---- C: nesting ----

#[derive(Clone, Copy, Debug)]
enum K {
    Bind,
    Volume,
    Hidden,
    Redacted,
}

fn fs_with_everything() -> FakeFs {
    let mut f = fs();
    f.dir("/data/proj/secrets/inner");
    f.file("/data/proj/secrets/inner/.env");
    f
}

fn mount(kind: K, at: &str, host: &str) -> String {
    match kind {
        K::Bind => rw(host, at),
        K::Volume => vol(at),
        K::Hidden => hidden(at),
        K::Redacted => redacted(at),
    }
}

/// Outer mount at `/work` (bind of `/data/proj`, or a volume, a hidden or
/// a redacted mount) and an inner one at `/work/secrets`.
fn nested(outer: Option<K>, inner: K) -> Result<Validated, Vec<ConfigError>> {
    let mut ms = Vec::new();
    // A hidden or redacted outer mount sits inside a bind mount, so it can
    // itself enclose something.
    match outer {
        Some(K::Hidden) | Some(K::Redacted) => {
            ms.push(rw("/data/proj", "/work"));
            ms.push(mount(outer.unwrap(), "/work/secrets", ""));
            let at = "/work/secrets/inner";
            ms.push(mount(inner, at, "/data/other"));
        }
        Some(o) => {
            ms.push(mount(o, "/work", "/data/proj"));
            ms.push(mount(inner, "/work/secrets", "/data/other"));
        }
        None => ms.push(mount(inner, "/work/secrets", "/data/other")),
    }
    run(&ms, &fs_with_everything())
}

fn assert_nesting_refused(r: Result<Validated, Vec<ConfigError>>, needles: &[&str]) {
    let errs = r.expect_err("should be refused");
    let found = errs
        .iter()
        .filter(|e| e.path().ends_with(".at"))
        .any(|e| needles.iter().all(|n| e.message().contains(n)));
    assert!(found, "no error at `.at` with {needles:?}: {errs:?}");
}

#[test]
fn bind_and_volume_inside_bind_volume_or_nothing_are_allowed() {
    for inner in [K::Bind, K::Volume] {
        for outer in [None, Some(K::Bind), Some(K::Volume)] {
            nested(outer, inner)
                .unwrap_or_else(|e| panic!("{inner:?} inside {outer:?} should pass: {e:?}"));
        }
    }
}

#[test]
fn bind_and_volume_inside_hidden_or_redacted_are_refused() {
    for inner in [K::Bind, K::Volume] {
        for outer in [K::Hidden, K::Redacted] {
            assert_nesting_refused(nested(Some(outer), inner), &["mounts[1]", "/work/secrets"]);
        }
    }
}

#[test]
fn hidden_is_allowed_inside_a_bind_only() {
    // In a bind mount: the covered path must exist; `secrets` does.
    let r = run(&[rw("/data/proj", "/work"), hidden("/work/secrets")], &fs());
    assert!(r.is_ok(), "{r:?}");
    assert_nesting_refused(
        nested(Some(K::Volume), K::Hidden),
        &["mounts[0]", "hides nothing on the host"],
    );
    assert_nesting_refused(nested(Some(K::Hidden), K::Hidden), &["mounts[1]"]);
    assert_nesting_refused(nested(Some(K::Redacted), K::Hidden), &["mounts[1]"]);
    assert_nesting_refused(nested(None, K::Hidden), &["nothing to hide"]);
}

#[test]
fn redacted_is_allowed_inside_a_bind_only() {
    let r = run(&[rw("/data/proj", "/work"), redacted("/work/.env")], &fs());
    assert!(r.is_ok(), "{r:?}");
    assert_nesting_refused(nested(Some(K::Volume), K::Redacted), &["mounts[0]"]);
    assert_nesting_refused(nested(Some(K::Hidden), K::Redacted), &["mounts[1]"]);
    assert_nesting_refused(nested(Some(K::Redacted), K::Redacted), &["mounts[1]"]);
    assert_nesting_refused(nested(None, K::Redacted), &["nothing to"]);
}

#[test]
fn the_enclosing_mount_is_the_longest_ancestor_by_components() {
    // `/data/w2` is not inside `/data/w`; the volume at `/work/a` encloses
    // `/work/a/b`, not the bind at `/work`.
    let r = run(
        &[
            rw("/data/proj", "/work"),
            vol("/work/a"),
            hidden("/work/a/b"),
        ],
        &fs(),
    );
    assert_nesting_refused(r, &["mounts[1]", "hides nothing on the host"]);
    let r = run(&[rw("/data/proj", "/data/w"), vol("/data/w2")], &fs());
    let v = r.unwrap();
    // `/data/w2` has no enclosing bind mount, so nothing is created.
    assert_eq!(v.mounts[1].check, MountCheck::Volume { to_create: vec![] });
}

// ---- D: hidden and redacted ----

fn covered(v: &Validated, i: usize) -> (&Path, usize, HostKind) {
    match &v.mounts[i].check {
        MountCheck::Covered {
            host,
            enclosing,
            kind,
        } => (host.as_path(), *enclosing, *kind),
        other => panic!("not covered: {other:?}"),
    }
}

#[test]
fn the_configuration_example_passes_with_the_right_covered_paths() {
    let v = ok(
        &[
            &rw("/data/proj", "/work"),
            &hidden("/work/secrets"),
            &redacted("/work/.env"),
        ],
        &fs(),
    );
    assert_eq!(
        covered(&v, 1),
        (Path::new("/data/proj/secrets"), 0, HostKind::Directory)
    );
    assert_eq!(
        covered(&v, 2),
        (Path::new("/data/proj/.env"), 0, HostKind::File)
    );
}

#[test]
fn hidden_may_cover_a_file() {
    let v = ok(&[&rw("/data/proj", "/work"), &hidden("/work/.env")], &fs());
    assert_eq!(covered(&v, 1).2, HostKind::File);
}

#[test]
fn a_covered_path_that_does_not_exist_is_refused() {
    let errs = refused(&[&rw("/data/proj", "/work"), &hidden("/work/nope")], &fs());
    assert_one(
        &errs,
        "mounts[1].at",
        &[
            "/data/proj/nope",
            "does not exist",
            "create it or remove the mount",
        ],
    );
}

#[test]
fn a_covered_path_that_is_a_symlink_is_refused() {
    let mut f = fs();
    f.symlink("/data/proj/link", "/data/other");
    let errs = refused(&[&rw("/data/proj", "/work"), &hidden("/work/link")], &f);
    assert_one(
        &errs,
        "mounts[1].at",
        &[
            "symbolic link",
            "hide the link's target",
            "replace the link",
        ],
    );
}

#[test]
fn a_symlinked_folder_on_the_way_is_refused() {
    let mut f = fs();
    f.file("/data/other/key");
    f.symlink("/data/proj/via", "/data/other");
    let errs = refused(&[&rw("/data/proj", "/work"), &hidden("/work/via/key")], &f);
    assert_one(&errs, "mounts[1].at", &["/data/proj/via", "symbolic link"]);
}

#[test]
fn redacted_on_a_folder_is_refused() {
    let errs = refused(
        &[&rw("/data/proj", "/work"), &redacted("/work/secrets")],
        &fs(),
    );
    assert_one(&errs, "mounts[1].at", &["regular file", "dotenv"]);
}

#[test]
fn the_same_folder_bound_elsewhere_is_refused_naming_both_mounts() {
    let errs = refused(
        &[
            &rw("/data/proj", "/work"),
            &ro("/data/proj", "/data/copy"),
            &hidden("/work/secrets"),
        ],
        &fs(),
    );
    assert_one(
        &errs,
        "mounts[2].at",
        &["mounts[1]", "mounts[2]", "/data/copy"],
    );
}

#[test]
fn another_bind_inside_the_covered_path_is_refused() {
    let errs = refused(
        &[
            &rw("/data/proj", "/work"),
            &ro("/data/proj/secrets/inner", "/data/inner"),
            &hidden("/work/secrets"),
        ],
        &fs_with_everything(),
    );
    assert_one(&errs, "mounts[2].at", &["mounts[1]", "mounts[2]"]);
}

#[test]
fn a_second_mount_that_covers_the_same_path_is_the_exception() {
    // `/data/other/proj` brings the same folder in; it hides `secrets` too.
    let mut f = fs();
    f.symlink("/data/proj2", "/data/proj");
    let v = ok(
        &[
            &rw("/data/proj", "/work"),
            &hidden("/work/secrets"),
            &ro("/data/proj2", "/data/b"),
            &hidden("/data/b/secrets"),
        ],
        &f,
    );
    assert_eq!(covered(&v, 1).0, Path::new("/data/proj/secrets"));
    assert_eq!(covered(&v, 3).0, Path::new("/data/proj/secrets"));
}

#[test]
fn the_exception_needs_the_same_path_not_another_one() {
    // The second mount hides `src`, not `secrets`: `secrets` stays visible.
    let errs = refused(
        &[
            &rw("/data/proj", "/work"),
            &hidden("/work/secrets"),
            &ro("/data/proj", "/data/b"),
            &hidden("/data/b/src"),
        ],
        &fs(),
    );
    assert!(errs.iter().any(|e| e.path() == "mounts[1].at"), "{errs:?}");
    assert!(errs.iter().any(|e| e.path() == "mounts[3].at"), "{errs:?}");
}

// ---- E: mount points ----

fn to_create(v: &Validated, i: usize) -> Vec<ToCreate> {
    match &v.mounts[i].check {
        MountCheck::Bind { to_create, .. } | MountCheck::Volume { to_create } => to_create.clone(),
        other => panic!("no mount point: {other:?}"),
    }
}

fn tc(path: &str, kind: HostKind) -> ToCreate {
    ToCreate {
        path: PathBuf::from(path),
        kind,
    }
}

#[test]
fn a_missing_volume_mount_point_is_listed_with_its_missing_parents() {
    let v = ok(
        &[&rw("/data/proj", "/work"), &vol("/work/cache/deep")],
        &fs(),
    );
    assert_eq!(
        to_create(&v, 1),
        vec![
            tc("/data/proj/cache", HostKind::Directory),
            tc("/data/proj/cache/deep", HostKind::Directory),
        ]
    );
}

#[test]
fn an_existing_mount_point_needs_nothing() {
    let v = ok(&[&rw("/data/proj", "/work"), &vol("/work/src")], &fs());
    assert!(to_create(&v, 1).is_empty());
}

#[test]
fn a_file_bind_into_a_missing_file_is_listed_as_a_file() {
    let mut f = fs();
    f.file("/data/other/conf");
    let v = ok(
        &[
            &rw("/data/proj", "/work"),
            &ro("/data/other/conf", "/work/etc/conf"),
        ],
        &f,
    );
    assert_eq!(
        to_create(&v, 1),
        vec![
            tc("/data/proj/etc", HostKind::Directory),
            tc("/data/proj/etc/conf", HostKind::File),
        ]
    );
}

#[test]
fn a_folder_bind_onto_an_existing_file_is_refused() {
    let errs = refused(
        &[&rw("/data/proj", "/work"), &ro("/data/other", "/work/.env")],
        &fs(),
    );
    assert_one(
        &errs,
        "mounts[1].at",
        &["/data/proj/.env", "file", "folder"],
    );
}

#[test]
fn a_file_bind_onto_an_existing_folder_is_refused() {
    let mut f = fs();
    f.file("/data/other/conf");
    let errs = refused(
        &[
            &rw("/data/proj", "/work"),
            &ro("/data/other/conf", "/work/src"),
        ],
        &f,
    );
    assert_one(&errs, "mounts[1].at", &["/data/proj/src", "folder", "file"]);
}

#[test]
fn a_symlink_in_the_mount_point_path_is_refused() {
    let mut f = fs();
    f.symlink("/data/proj/link", "/data/other");
    let errs = refused(&[&rw("/data/proj", "/work"), &vol("/work/link/x")], &f);
    assert_one(&errs, "mounts[1].at", &["/data/proj/link", "symbolic link"]);
    let errs = refused(&[&rw("/data/proj", "/work"), &vol("/work/link")], &f);
    assert_one(&errs, "mounts[1].at", &["symbolic link"]);
}

#[test]
fn a_volume_inside_a_volume_lists_nothing_to_create() {
    let v = ok(&[&vol("/work"), &vol("/work/a/b")], &fs());
    assert!(to_create(&v, 0).is_empty());
    assert!(to_create(&v, 1).is_empty());
}

// ---- F: warnings ----

#[test]
fn overlapping_rw_and_ro_binds_warn_at_the_ro_mount() {
    let v = ok(
        &[
            &rw("/data/proj", "/work"),
            &ro("/data/proj/src", "/data/src"),
        ],
        &fs(),
    );
    assert_eq!(v.warnings.len(), 1, "{:?}", v.warnings);
    assert_eq!(v.warnings[0].path, "mounts[1].mode");
    assert!(v.warnings[0].message.contains("mounts[0]"));
    assert!(v.warnings[0].message.contains("read-write"));
}

#[test]
fn overlap_warns_in_either_order_and_not_for_two_rw_or_two_ro() {
    let v = ok(
        &[&ro("/data/proj", "/data/b"), &rw("/data/proj/src", "/work")],
        &fs(),
    );
    assert_eq!(v.warnings.len(), 1);
    assert_eq!(v.warnings[0].path, "mounts[0].mode");
    let v = ok(
        &[
            &rw("/data/proj", "/work"),
            &rw("/data/proj/src", "/data/src"),
        ],
        &fs(),
    );
    assert!(v.warnings.is_empty());
    let v = ok(
        &[
            &ro("/data/proj", "/data/b"),
            &ro("/data/proj/src", "/data/src"),
        ],
        &fs(),
    );
    assert!(v.warnings.is_empty());
    let v = ok(
        &[&rw("/data/proj", "/work"), &ro("/data/other", "/data/o")],
        &fs(),
    );
    assert!(v.warnings.is_empty());
}

#[test]
fn an_rw_single_file_warns_and_an_ro_one_does_not() {
    let v = ok(&[&rw("/data/proj/.env", "/work/.env")], &fs());
    assert_eq!(v.warnings.len(), 1, "{:?}", v.warnings);
    assert_eq!(v.warnings[0].path, "mounts[0].host");
    assert!(v.warnings[0].message.contains("rename"));
    assert!(v.warnings[0].message.contains("folder"));
    let v = ok(&[&ro("/data/proj/.env", "/work/.env")], &fs());
    assert!(v.warnings.is_empty());
}

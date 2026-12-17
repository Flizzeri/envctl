#![allow(clippy::unwrap_used, clippy::expect_used)]

use envctl_config::testing::FakeFs;
use envctl_config::{
    ConfigError, Environment, HostKind, Inputs, MountCheck, Platform, Validated, parse, validate,
};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// The required inputs, naming paths that do not exist on the fake host.
fn bare() -> Inputs {
    Inputs::new(
        Platform::Linux,
        "/envctl/config",
        "/envctl/state",
        "/envctl/ctl.sock",
        "/envctl/env.toml",
    )
    .with_engine_socket("/envctl/engine.sock")
}

fn env(mounts: &[(&str, &str)]) -> Environment {
    let items: Vec<String> = mounts
        .iter()
        .enumerate()
        .map(|(i, (host, mode))| {
            format!(r#"{{ at = "/work/m{i}", mode = "{mode}", host = "{host}" }}"#)
        })
        .collect();
    let src = format!(
        "envctl = 1\nname = \"x\"\nmounts = [\n{}\n]\n",
        items.join(",\n")
    );
    parse(&src).unwrap_or_else(|e| panic!("test input must parse:\n{e}"))
}

fn base() -> FakeFs {
    let mut fs = FakeFs::new();
    fs.dir("/home/u/code/x");
    fs.file("/home/u/notes.txt");
    fs.dir("/data/proj");
    fs
}

fn inputs() -> Inputs {
    bare().with_home("/home/u")
}

fn ok(env: &Environment, inputs: &Inputs, fs: &FakeFs) -> Validated {
    validate(env, inputs, fs).unwrap_or_else(|e| panic!("should validate, got:\n{e}"))
}

fn refused(env: &Environment, inputs: &Inputs, fs: &FakeFs) -> Vec<ConfigError> {
    validate(env, inputs, fs)
        .expect_err("should be refused")
        .errors()
        .to_vec()
}

fn bind(v: &Validated, i: usize) -> (&Path, HostKind) {
    match &v.mounts[i].check {
        MountCheck::Bind { resolved, kind, .. } => (resolved.as_path(), *kind),
        other => panic!("not a checked bind: {other:?}"),
    }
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

// ---- accepted ----

#[test]
fn tilde_alone_expands_to_home_which_the_tiers_then_refuse() {
    // Expansion is checked here; refusing the home folder is a tier rule.
    let errs = refused(&env(&[("~", "rw")]), &inputs(), &base());
    assert_one(
        &errs,
        "mounts[0].host",
        &["`~` resolves to `/home/u`", "home folder"],
    );
}

#[test]
fn tilde_slash_is_under_home() {
    let v = ok(&env(&[("~/code/x", "ro")]), &inputs(), &base());
    assert_eq!(
        bind(&v, 0),
        (Path::new("/home/u/code/x"), HostKind::Directory)
    );
}

#[test]
fn absolute_paths_need_no_tilde_expansion() {
    // (Without a home folder they are refused by the tiers; see validate_tiers.)
    let v = ok(&env(&[("/data/proj", "rw")]), &inputs(), &base());
    assert_eq!(bind(&v, 0), (Path::new("/data/proj"), HostKind::Directory));
}

#[test]
fn a_symlink_to_a_directory_resolves_to_the_target() {
    let mut fs = base();
    fs.symlink("/home/u/proj", "/data/proj");
    let v = ok(&env(&[("~/proj", "rw")]), &inputs(), &fs);
    assert_eq!(bind(&v, 0), (Path::new("/data/proj"), HostKind::Directory));
}

#[test]
fn a_symlink_to_a_regular_file_is_a_file() {
    let mut fs = base();
    fs.symlink("/home/u/n", "notes.txt");
    let v = ok(&env(&[("~/n", "ro")]), &inputs(), &fs);
    assert_eq!(
        bind(&v, 0),
        (Path::new("/home/u/notes.txt"), HostKind::File)
    );
}

#[test]
fn other_modes_are_checked_by_the_container_path_rules() {
    let src = r#"
envctl = 1
name = "x"
mounts = [
  { at = "/work", mode = "rw", host = "/data/proj" },
  { at = "/work/v", mode = "volume" },
  { at = "/work/h", mode = "hidden" },
  { at = "/work/r", mode = "redacted" },
]
"#;
    let mut fs = base();
    fs.dir("/data/proj/h");
    fs.file("/data/proj/r");
    let v = ok(&parse(src).unwrap(), &inputs(), &fs);
    assert_eq!(v.mounts.len(), 4);
    assert!(matches!(v.mounts[0].check, MountCheck::Bind { .. }));
    assert!(matches!(v.mounts[1].check, MountCheck::Volume { .. }));
    for m in &v.mounts[2..] {
        assert!(matches!(m.check, MountCheck::Covered { .. }));
    }
    assert!(v.warnings.is_empty());
}

// ---- refused ----

#[test]
fn tilde_with_home_unset_is_refused() {
    let errs = refused(&env(&[("~/x", "rw")]), &bare(), &base());
    assert_one(&errs, "mounts[0].host", &["~/x", "HOME", "not set"]);
}

#[test]
fn tilde_with_empty_home_is_refused() {
    let errs = refused(&env(&[("~", "rw")]), &bare().with_home(""), &base());
    assert_one(&errs, "mounts[0].host", &["empty"]);
}

#[test]
fn tilde_with_relative_home_is_refused() {
    let errs = refused(&env(&[("~/x", "rw")]), &bare().with_home("home/u"), &base());
    assert_one(&errs, "mounts[0].host", &["absolute", "home/u"]);
}

#[test]
fn each_tilde_mount_gets_its_own_error() {
    let errs = refused(
        &env(&[("~/a", "rw"), ("/data/proj", "rw"), ("~", "ro")]),
        &bare(),
        &base(),
    );
    assert_eq!(errs.len(), 3, "{errs:?}");
    assert_eq!(errs[0].path(), "mounts[0].host");
    assert!(errs[0].message().contains("uses `~`"));
    // The absolute mount is refused by the tiers: no home, no protected locations.
    assert_eq!(errs[1].path(), "mounts[1].host");
    assert!(errs[1].message().contains("home folder is unknown"));
    assert_eq!(errs[2].path(), "mounts[2].host");
    assert!(errs[2].message().contains("uses `~`"));
}

#[test]
fn a_missing_path_is_refused_and_not_created() {
    let errs = refused(&env(&[("~/nope", "rw")]), &inputs(), &base());
    assert_one(
        &errs,
        "mounts[0].host",
        &[
            "~/nope",
            "/home/u/nope",
            "does not exist",
            "does not create host paths",
        ],
    );
}

#[test]
fn a_socket_is_refused_naming_the_kind() {
    let mut fs = base();
    fs.socket("/data/sock");
    let errs = refused(&env(&[("/data/sock", "rw")]), &inputs(), &fs);
    assert_one(&errs, "mounts[0].host", &["/data/sock", "socket"]);
}

#[test]
fn a_device_or_other_is_refused_naming_the_kind() {
    let mut fs = base();
    fs.other("/data/dev");
    fs.symlink("/home/u/d", "/data/dev");
    let errs = refused(&env(&[("~/d", "ro")]), &inputs(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &["/home/u/d", "/data/dev", "device"],
    );
}

#[test]
fn a_resolved_name_with_a_comma_is_refused() {
    let mut fs = base();
    fs.dir("/data/a,b");
    fs.symlink("/home/u/ab", "/data/a,b");
    let errs = refused(&env(&[("~/ab", "rw")]), &inputs(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &["~/ab", "/data/a,b", "`,`", "symbolic link"],
    );
}

#[test]
fn a_resolved_name_with_a_control_character_is_refused_and_escaped() {
    let mut fs = base();
    fs.dir("/data/a\nb");
    fs.symlink("/home/u/ab", "/data/a\nb");
    let errs = refused(&env(&[("~/ab", "rw")]), &inputs(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &["control character", "\\n", "symbolic link"],
    );
    assert!(
        !errs[0].message().contains('\n'),
        "raw control char in message"
    );
}

#[test]
fn a_resolved_name_that_is_not_utf8_is_refused() {
    let mut fs = base();
    let bad = PathBuf::from(OsStr::from_bytes(b"/data/\xff"));
    fs.dir(&bad);
    fs.symlink("/home/u/bad", &bad);
    let errs = refused(&env(&[("~/bad", "rw")]), &inputs(), &fs);
    assert_one(&errs, "mounts[0].host", &["UTF-8", "symbolic link"]);
}

#[test]
fn all_errors_across_mounts_come_in_one_pass() {
    let mut fs = base();
    fs.socket("/data/sock");
    let errs = refused(
        &env(&[
            ("/data/sock", "rw"),
            ("/data/proj", "rw"),
            ("/data/missing", "ro"),
        ]),
        &inputs(),
        &fs,
    );
    assert_eq!(errs.len(), 2, "{errs:?}");
    assert_eq!(errs[0].path(), "mounts[0].host");
    assert_eq!(errs[1].path(), "mounts[2].host");
}

#![allow(clippy::unwrap_used, clippy::expect_used)]

use envctl_config::testing::FakeFs;
use envctl_config::{
    ConfigError, Environment, Inputs, MountCheck, Platform, Validated, parse, validate,
};
use std::path::{Path, PathBuf};

fn env(mounts: &[(&str, &str, bool)]) -> Environment {
    let items: Vec<String> = mounts
        .iter()
        .enumerate()
        .map(|(i, (host, mode, sensitive))| {
            let s = if *sensitive { ", sensitive = true" } else { "" };
            format!(r#"{{ at = "/work/m{i}", mode = "{mode}", host = "{host}"{s} }}"#)
        })
        .collect();
    let src = format!(
        "envctl = 1\nname = \"x\"\nmounts = [\n{}\n]\n",
        items.join(",\n")
    );
    parse(&src).unwrap_or_else(|e| panic!("test input must parse:\n{e}"))
}

fn one(host: &str, mode: &str, sensitive: bool) -> Environment {
    env(&[(host, mode, sensitive)])
}

/// The required inputs, naming paths that do not exist on the fake host.
fn base(platform: Platform) -> Inputs {
    Inputs::new(
        platform,
        "/envctl/config",
        "/envctl/state",
        "/envctl/ctl.sock",
        "/envctl/env.toml",
    )
}

fn bare() -> Inputs {
    base(Platform::Linux).with_engine_socket("/envctl/engine.sock")
}

fn linux_no_engine() -> Inputs {
    base(Platform::Linux).with_home("/home/u")
}

fn linux() -> Inputs {
    linux_no_engine().with_engine_socket("/envctl/engine.sock")
}

fn mac() -> Inputs {
    base(Platform::MacOs)
        .with_home("/Users/u")
        .with_engine_socket("/envctl/engine.sock")
}

/// A Linux host with a home folder and some ordinary folders.
fn linux_fs() -> FakeFs {
    let mut fs = FakeFs::new();
    fs.dir("/home/u/code");
    fs.dir("/data/proj");
    fs.dir("/etc/ssh");
    fs.dir("/usr/share");
    fs.dir("/var/lib");
    fs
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

fn assert_one(errs: &[ConfigError], path: &str, needles: &[&str]) {
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].path(), path, "{}", errs[0]);
    for n in needles {
        assert!(
            errs[0].message().contains(n),
            "{:?} lacks {n:?}",
            errs[0].message()
        );
    }
}

fn assert_always_refused(host: &str, inputs: &Inputs, fs: &FakeFs, needles: &[&str]) {
    // `sensitive` must not help.
    for sensitive in [false, true] {
        let errs = refused(&one(host, "rw", sensitive), inputs, fs);
        assert_one(&errs, "mounts[0].host", needles);
        assert!(
            !errs[0].message().contains("add `sensitive = true`"),
            "a refused mount must not offer the opt-in: {}",
            errs[0]
        );
    }
}

fn creds(v: &Validated, i: usize) -> Vec<PathBuf> {
    match &v.mounts[i].check {
        MountCheck::Bind { credentials, .. } => credentials.clone(),
        other => panic!("not a bind: {other:?}"),
    }
}

// ---- refused: the root and the home folder ----

#[test]
fn the_root_is_refused() {
    assert_always_refused("/", &linux(), &linux_fs(), &["`/`", "root"]);
}

#[test]
fn the_home_folder_is_refused_with_advice() {
    let errs = refused(&one("~", "rw", false), &linux(), &linux_fs());
    assert_one(
        &errs,
        "mounts[0].host",
        &[
            "/home/u",
            "home folder",
            "envctl's own state",
            "mount the folders that are needed",
        ],
    );
    assert!(!errs[0].message().contains("add `sensitive = true`"));
}

#[test]
fn the_home_folder_is_refused_even_with_sensitive() {
    let errs = refused(&one("~", "ro", true), &linux(), &linux_fs());
    assert_one(&errs, "mounts[0].host", &["home folder"]);
}

#[test]
fn a_home_with_a_netrc_is_refused_as_home_not_as_a_credential_opt_in() {
    let mut fs = linux_fs();
    fs.file("/home/u/.netrc");
    let errs = refused(&one("~", "rw", false), &linux(), &fs);
    assert_one(&errs, "mounts[0].host", &["home folder"]);
    assert!(!errs[0].message().contains("add `sensitive = true`"));
}

// ---- refused: envctl's own files, the engine, the env file ----

fn own_inputs() -> Inputs {
    Inputs::new(
        Platform::Linux,
        "/home/u/.config/envctl",
        "/home/u/.local/state/envctl",
        "/data/run/envctl.sock",
        "/home/u/code/env.toml",
    )
    .with_home("/home/u")
    .with_engine_socket("/data/engine/podman.sock")
    .with_xdg_runtime_dir("/run/user/1000")
}

fn own_fs() -> FakeFs {
    let mut fs = linux_fs();
    fs.dir("/home/u/.config/envctl/sub");
    fs.dir("/home/u/.local/state/envctl/sub");
    fs.socket("/data/run/envctl.sock");
    fs.socket("/data/engine/podman.sock");
    fs.file("/home/u/code/env.toml");
    fs
}

#[test]
fn envctl_config_and_state_are_refused_equal_inside_and_containing() {
    let fs = own_fs();
    let i = own_inputs();
    for host in [
        "/home/u/.config/envctl",
        "/home/u/.config/envctl/sub",
        "/home/u/.config",
        "/home/u/.local/state/envctl",
        "/home/u/.local/state/envctl/sub",
        "/home/u/.local/state",
    ] {
        assert_always_refused(host, &i, &fs, &["envctl"]);
    }
}

#[test]
fn the_control_socket_is_refused_when_a_mount_contains_it() {
    assert_always_refused("/data/run", &own_inputs(), &own_fs(), &["control socket"]);
}

#[test]
fn the_engine_socket_is_refused_when_a_mount_contains_it() {
    assert_always_refused("/data/engine", &own_inputs(), &own_fs(), &["engine socket"]);
}

#[test]
fn engine_folders_are_refused() {
    let mut fs = linux_fs();
    let folders = [
        "/home/u/.docker",
        "/home/u/.colima",
        "/home/u/.lima",
        "/home/u/.orbstack",
        "/home/u/.rd",
        "/home/u/.local/share/containers",
        "/home/u/.config/containers",
        "/run/user/1000/podman",
    ];
    for f in folders {
        fs.dir(f);
    }
    let i = linux().with_xdg_runtime_dir("/run/user/1000");
    for f in folders {
        assert_always_refused(f, &i, &fs, &["engine"]);
    }
}

#[test]
fn the_docker_desktop_folder_is_an_engine_folder_on_macos_only() {
    let mut fs = FakeFs::new();
    fs.dir("/Users/u/Library/Containers/com.docker.docker");
    assert_always_refused(
        "/Users/u/Library/Containers/com.docker.docker",
        &mac(),
        &fs,
        &["engine"],
    );
    // On Linux the same path is just a folder.
    let mut fs = FakeFs::new();
    fs.dir("/home/u/Library/Containers/com.docker.docker");
    ok(
        &one("/home/u/Library/Containers/com.docker.docker", "rw", false),
        &linux(),
        &fs,
    );
}

#[test]
fn an_rw_mount_containing_the_env_file_is_refused_and_ro_is_allowed() {
    let fs = own_fs();
    let i = own_inputs();
    let errs = refused(&one("/home/u/code", "rw", false), &i, &fs);
    assert_one(&errs, "mounts[0].host", &["environment file", "env.toml"]);
    // The same mount, read-only, is allowed.
    ok(&one("/home/u/code", "ro", false), &i, &fs);
}

#[test]
fn an_rw_mount_of_the_env_file_itself_is_refused() {
    let errs = refused(
        &one("/home/u/code/env.toml", "rw", false),
        &own_inputs(),
        &own_fs(),
    );
    assert_one(&errs, "mounts[0].host", &["environment file"]);
}

#[test]
fn protected_locations_that_do_not_exist_are_skipped() {
    // Nothing of envctl's, no engine socket: nothing to be inside.
    ok(&one("/data/proj", "rw", false), &own_inputs(), &linux_fs());
}

// ---- refused: system paths ----

#[test]
fn linux_system_paths_are_refused() {
    let fs = linux_fs();
    for host in ["/etc/ssh", "/etc", "/usr/share", "/var/lib"] {
        assert_always_refused(host, &linux(), &fs, &["system path"]);
    }
}

#[test]
fn macos_system_paths_are_refused() {
    let mut fs = FakeFs::new();
    fs.dir("/Users/u/code");
    fs.dir("/private/tmp/x");
    fs.dir("/Library/x");
    for host in ["/private/tmp/x", "/Library/x"] {
        assert_always_refused(host, &mac(), &fs, &["system path"]);
    }
}

#[test]
fn the_platform_decides_which_paths_are_system_paths() {
    // `/etc` is not in the macOS list (it links into `/private`), `/Library` not in Linux's.
    let mut fs = FakeFs::new();
    fs.dir("/Users/u/code");
    fs.dir("/Library/x");
    ok(
        &one("/Library/x", "rw", false),
        &linux().with_home("/Users/u"),
        &fs,
    );
}

#[test]
fn a_symlink_into_a_system_path_is_refused() {
    let mut fs = linux_fs();
    fs.symlink("/data/sneaky", "/etc/ssh");
    let errs = refused(&one("/data/sneaky", "rw", false), &linux(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &["/data/sneaky", "/etc/ssh", "system path"],
    );
}

#[test]
fn a_system_path_that_is_a_symlink_is_checked_at_its_target() {
    // `/bin` is a link to a folder outside the system list.
    let mut fs = linux_fs();
    fs.dir("/opt/realbin");
    fs.symlink("/bin", "/opt/realbin");
    fs.dir("/data/other");
    assert_always_refused("/opt/realbin", &linux(), &fs, &["system path"]);
    ok(&one("/data/other", "rw", false), &linux(), &fs);
}

// ---- allowed ----

#[test]
fn a_home_under_a_system_path_is_not_a_system_path() {
    let mut fs = FakeFs::new();
    fs.dir("/var/home/u/code");
    fs.dir("/var/lib");
    let i = bare().with_home("/var/home/u");
    ok(&one("/var/home/u/code", "rw", false), &i, &fs);
    ok(&one("~/code", "rw", false), &i, &fs);
    // The home folder itself is refused, but as the home folder.
    let errs = refused(&one("~", "rw", false), &i, &fs);
    assert_one(&errs, "mounts[0].host", &["home folder"]);
    // Elsewhere under /var is still a system path.
    assert_always_refused("/var/lib", &i, &fs, &["system path"]);
}

#[test]
fn removable_media_under_run_media_is_allowed_on_linux() {
    let mut fs = linux_fs();
    fs.dir("/run/media/u/usb");
    fs.dir("/run/other");
    ok(&one("/run/media/u/usb", "rw", false), &linux(), &fs);
    assert_always_refused("/run/other", &linux(), &fs, &["system path"]);
}

#[test]
fn ordinary_macos_and_unix_locations_are_allowed() {
    let mut fs = FakeFs::new();
    fs.dir("/Users/u/code");
    fs.dir("/Volumes/x");
    fs.dir("/opt/homebrew");
    fs.dir("/nix/store");
    for host in ["/Users/u/code", "/Volumes/x", "/opt/homebrew", "/nix/store"] {
        ok(&one(host, "rw", false), &mac(), &fs);
    }
    ok(
        &one("/nix/store", "ro", false),
        &linux().with_home("/Users/u"),
        &fs,
    );
}

// ---- no home folder ----

#[test]
fn without_a_home_folder_every_bind_mount_is_refused() {
    let fs = linux_fs();
    let errs = refused(&one("/data/proj", "rw", false), &bare(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &["home folder", "unknown", "protected locations"],
    );
    for home in ["", "relative/home"] {
        let errs = refused(
            &one("/data/proj", "ro", false),
            &bare().with_home(home),
            &fs,
        );
        assert_one(&errs, "mounts[0].host", &["home folder"]);
    }
}

#[test]
fn mounts_other_than_bind_do_not_need_a_home_folder() {
    let v = ok(
        &parse("envctl = 1\nname = \"x\"\nmounts = [{ at = \"/work/v\", mode = \"volume\" }]\n")
            .unwrap(),
        &bare(),
        &linux_fs(),
    );
    assert_eq!(v.mounts[0].check, MountCheck::Volume { to_create: vec![] });
}

// ---- credentials ----

fn cred_fs() -> FakeFs {
    let mut fs = linux_fs();
    fs.dir("/home/u/.ssh");
    fs
}

#[test]
fn ssh_without_sensitive_is_refused_with_the_line_to_add() {
    let errs = refused(&one("~/.ssh", "ro", false), &linux(), &cred_fs());
    assert_one(
        &errs,
        "mounts[0].host",
        &[
            "/home/u/.ssh",
            "sensitive = true",
            "host = \"~/.ssh\"",
            "at = \"/work/m0\"",
            "mode = \"ro\"",
        ],
    );
}

#[test]
fn ssh_with_sensitive_is_allowed_and_listed() {
    let v = ok(&one("~/.ssh", "ro", true), &linux(), &cred_fs());
    assert_eq!(creds(&v, 0), vec![PathBuf::from("/home/u/.ssh")]);
    assert!(v.warnings.is_empty());
}

#[test]
fn a_folder_containing_several_credential_folders_names_them_all() {
    let mut fs = linux_fs();
    fs.dir("/home/u/.config/gcloud");
    fs.dir("/home/u/.config/gh");
    fs.dir("/home/u/.config/op");
    fs.dir("/home/u/.config/other");
    let errs = refused(&one("~/.config", "ro", false), &linux(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &[
            "/home/u/.config/gcloud",
            "/home/u/.config/gh",
            "/home/u/.config/op",
            "sensitive = true",
        ],
    );
    assert!(!errs[0].message().contains("other"));
    let v = ok(&one("~/.config", "ro", true), &linux(), &fs);
    assert_eq!(creds(&v, 0).len(), 3);
}

#[test]
fn a_credential_file_is_covered_by_a_mount_that_contains_it() {
    // A mount of `/home` contains the home folder and so `~/.npmrc`; with
    // only that file present, it is the only location covered.
    let mut fs = FakeFs::new();
    fs.file("/home/u/.npmrc");
    let errs = refused(&one("/home", "ro", false), &linux(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &["/home/u/.npmrc", "sensitive = true"],
    );
    let v = ok(&one("/home", "ro", true), &linux(), &fs);
    assert_eq!(creds(&v, 0), vec![PathBuf::from("/home/u/.npmrc")]);
}

#[test]
fn mounting_a_credential_file_itself_needs_sensitive() {
    let mut fs = linux_fs();
    fs.file("/home/u/.netrc");
    let errs = refused(&one("~/.netrc", "ro", false), &linux(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &["/home/u/.netrc", "sensitive = true"],
    );
    ok(&one("~/.netrc", "ro", true), &linux(), &fs);
}

#[test]
fn a_mount_inside_a_credential_folder_is_covered() {
    let mut fs = cred_fs();
    fs.dir("/home/u/.ssh/keys");
    let errs = refused(&one("~/.ssh/keys", "ro", false), &linux(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &["/home/u/.ssh", "sensitive = true"],
    );
}

#[test]
fn a_case_alias_of_a_credential_folder_is_covered() {
    let mut fs = cred_fs();
    fs.alias("/home/U/.SSH", "/home/u/.ssh");
    let errs = refused(&one("/home/U/.SSH", "ro", false), &linux(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &["/home/u/.ssh", "sensitive = true"],
    );
}

#[test]
fn platform_specific_credential_locations() {
    let mut fs = FakeFs::new();
    fs.dir("/Users/u/Library/Keychains");
    fs.dir("/Users/u/Library/Application Support/Google/Chrome");
    fs.dir("/Users/u/.mozilla");
    fs.dir("/Users/u/.local/share/keyrings");
    let host = |p: &str| one(p, "ro", false);
    for p in [
        "/Users/u/Library/Keychains",
        "/Users/u/Library/Application Support/Google/Chrome",
    ] {
        refused(&host(p), &mac(), &fs);
        ok(&one(p, "ro", false), &linux().with_home("/Users/u"), &fs);
    }
    for p in ["/Users/u/.mozilla", "/Users/u/.local/share/keyrings"] {
        refused(&host(p), &linux().with_home("/Users/u"), &fs);
    }
    ok(
        &one("/Users/u/.local/share/keyrings", "ro", false),
        &mac(),
        &fs,
    );
}

#[test]
fn credential_folders_that_are_symlinks_are_checked_at_the_target() {
    // `~/.ssh` links into a dotfiles repository.
    let mut fs = linux_fs();
    fs.dir("/home/u/dotfiles/ssh");
    fs.dir("/home/u/dotfiles/other");
    fs.symlink("/home/u/.ssh", "/home/u/dotfiles/ssh");

    let errs = refused(&one("~/dotfiles", "ro", false), &linux(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &["/home/u/.ssh", "sensitive = true"],
    );
    let v = ok(&one("~/dotfiles", "ro", true), &linux(), &fs);
    assert_eq!(creds(&v, 0), vec![PathBuf::from("/home/u/.ssh")]);

    // Neither the repository's other folders nor the link's parent's other
    // content are covered.
    let v = ok(&one("~/dotfiles/other", "ro", false), &linux(), &fs);
    assert!(creds(&v, 0).is_empty());
}

#[test]
fn a_mount_containing_a_credential_symlinks_parent_covers_the_link() {
    // The link's target is elsewhere, so only the link's own name is in play.
    let mut fs = FakeFs::new();
    fs.dir("/data/ssh");
    fs.dir("/home/u");
    fs.symlink("/home/u/.ssh", "/data/ssh");
    let errs = refused(&one("/home", "ro", false), &linux(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &["/home/u/.ssh", "sensitive = true"],
    );
    // The target is covered through the link.
    let errs = refused(&one("/data", "ro", false), &linux(), &fs);
    assert_one(&errs, "mounts[0].host", &["/home/u/.ssh"]);
}

#[test]
fn sensitive_that_covers_nothing_warns_and_is_not_an_error() {
    let v = ok(&one("/data/proj", "rw", true), &linux(), &linux_fs());
    assert!(creds(&v, 0).is_empty());
    assert_eq!(v.warnings.len(), 1, "{:?}", v.warnings);
    assert_eq!(v.warnings[0].path, "mounts[0].sensitive");
    assert!(
        v.warnings[0]
            .message
            .contains("covers no credential location")
    );
}

#[test]
fn no_warning_when_sensitive_is_needed() {
    let v = ok(&one("~/.ssh", "ro", true), &linux(), &cred_fs());
    assert!(v.warnings.is_empty());
}

// ---- fail closed on unreadable protected locations ----

#[test]
fn an_unreadable_protected_location_refuses_the_mount_and_says_which() {
    let mut fs = cred_fs();
    fs.unreadable("/home/u/.ssh");
    let errs = refused(&one("/data/proj", "rw", false), &linux(), &fs);
    assert_one(
        &errs,
        "mounts[0].host",
        &["/home/u/.ssh", "could not be checked"],
    );
}

// ---- enumeration, for `plan --explain` ----

#[test]
fn the_protected_locations_can_be_listed_per_platform() {
    use envctl_config::{credential_locations, refused_locations};
    let l = credential_locations(Platform::Linux, Path::new("/home/u"));
    let m = credential_locations(Platform::MacOs, Path::new("/Users/u"));
    assert!(l.iter().any(|c| c.path == Path::new("/home/u/.ssh")));
    assert!(
        l.iter()
            .any(|c| c.path == Path::new("/home/u/.local/share/keyrings"))
    );
    assert!(
        !l.iter()
            .any(|c| c.path == Path::new("/home/u/Library/Keychains"))
    );
    assert!(
        m.iter()
            .any(|c| c.path == Path::new("/Users/u/Library/Keychains"))
    );
    let r = refused_locations(&own_inputs());
    assert!(
        r.iter()
            .any(|c| c.path == Path::new("/data/engine/podman.sock"))
    );
    assert!(r.iter().any(|c| c.path == Path::new("/etc")));
}

// ---- engine socket unknown ----

#[test]
fn without_an_engine_socket_there_is_a_warning_and_engine_folders_are_still_refused() {
    let mut fs = linux_fs();
    fs.dir("/home/u/.docker");
    let without = linux_no_engine();
    let v = ok(&one("/data/proj", "rw", false), &without, &fs);
    assert_eq!(v.warnings.len(), 1, "{:?}", v.warnings);
    assert!(
        v.warnings[0]
            .message
            .contains("engine's own socket could not be checked")
    );
    assert_always_refused("/home/u/.docker", &without, &fs, &["engine"]);
    // With the socket known there is no warning.
    let v = ok(
        &one("/data/proj", "rw", false),
        &without.with_engine_socket("/data/engine/podman.sock"),
        &fs,
    );
    assert!(v.warnings.is_empty());
}

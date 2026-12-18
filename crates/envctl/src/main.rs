//! The `envctl` binary: reads the real environment, then hands everything
//! to the library, which is what the tests exercise.

use clap::Parser;
use envctl::cli::Cli;
use envctl::dirs::EnvVars;
use envctl::engine::SystemRunner;
use envctl::inject::{StdinLines, SystemClock};
use envctl::run::{Context, platform_for_os, run};
use envctl_config::StdFs;
use std::ffi::OsStr;
use std::io::{IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::ExitCode;

/// The full path of `program`, found by searching `path` the way a shell
/// does. Folders that are not absolute are skipped: they would mean
/// something else wherever `ssh` runs.
fn find_in_path(program: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

fn main() -> ExitCode {
    // Usage errors exit with 2, and `--help` and `--version` with 0, in clap.
    let cli = Cli::parse();
    let mut stderr = std::io::stderr().lock();

    let platform = match platform_for_os(std::env::consts::OS) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(stderr, "envctl: {e}");
            return ExitCode::from(1);
        }
    };
    let ctx = Context {
        vars: EnvVars {
            home: std::env::var_os("HOME").map(Into::into),
            xdg_config_home: std::env::var_os("XDG_CONFIG_HOME").map(Into::into),
            xdg_state_home: std::env::var_os("XDG_STATE_HOME").map(Into::into),
            xdg_runtime_dir: std::env::var_os("XDG_RUNTIME_DIR").map(Into::into),
        },
        uid: rustix::process::getuid().as_raw(),
        platform,
        podman: find_in_path("podman", std::env::var_os("PATH").as_deref()),
        runner: &SystemRunner,
        fs: &StdFs,
        is_terminal: std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        input: &StdinLines,
        clock: &SystemClock,
    };
    let mut stdout = std::io::stdout().lock();
    let code = run(&cli, &ctx, &mut stdout, &mut stderr);
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    fn tool(dir: &std::path::Path, mode: u32) {
        let f = dir.join("podman");
        std::fs::write(&f, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn path_of(dirs: &[&std::path::Path]) -> std::ffi::OsString {
        std::env::join_paths(dirs).unwrap()
    }

    #[test]
    fn the_first_executable_in_an_absolute_folder_wins() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        tool(a.path(), 0o755);
        tool(b.path(), 0o755);
        let path = path_of(&[a.path(), b.path()]);
        assert_eq!(
            find_in_path("podman", Some(&path)),
            Some(a.path().join("podman"))
        );
    }

    #[test]
    fn a_file_that_is_not_executable_is_skipped() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        tool(a.path(), 0o644);
        tool(b.path(), 0o755);
        let path = path_of(&[a.path(), b.path()]);
        assert_eq!(
            find_in_path("podman", Some(&path)),
            Some(b.path().join("podman"))
        );
    }

    #[test]
    fn a_folder_is_not_a_program() {
        let a = tempfile::tempdir().unwrap();
        std::fs::create_dir(a.path().join("podman")).unwrap();
        assert_eq!(find_in_path("podman", Some(&path_of(&[a.path()]))), None);
    }

    #[test]
    fn relative_folders_and_an_empty_entry_are_skipped() {
        let a = tempfile::tempdir().unwrap();
        tool(a.path(), 0o755);
        let cwd_tool = std::env::current_dir().unwrap().join("podman");
        assert!(!cwd_tool.exists(), "the test needs a folder without podman");
        for path in [OsStr::new("."), OsStr::new(""), OsStr::new("bin:sbin")] {
            assert_eq!(find_in_path("podman", Some(path)), None, "{path:?}");
        }
        let mixed = [b".:".as_slice(), a.path().as_os_str().as_bytes()].concat();
        assert_eq!(
            find_in_path("podman", Some(OsStr::from_bytes(&mixed))),
            Some(a.path().join("podman"))
        );
    }

    #[test]
    fn no_path_or_no_match_is_none() {
        assert_eq!(find_in_path("podman", None), None);
        let a = tempfile::tempdir().unwrap();
        assert_eq!(find_in_path("podman", Some(&path_of(&[a.path()]))), None);
    }
}

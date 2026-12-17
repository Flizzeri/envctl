//! The `envctl` binary: reads the real environment, then hands everything
//! to the library, which is what the tests exercise.

use clap::Parser;
use envctl::cli::Cli;
use envctl::dirs::EnvVars;
use envctl::engine::SystemRunner;
use envctl::run::{Context, platform_for_os, run};
use envctl_config::StdFs;
use std::io::Write;
use std::process::ExitCode;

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
        runner: &SystemRunner,
        fs: &StdFs,
    };
    let mut stdout = std::io::stdout().lock();
    let code = run(&cli, &ctx, &mut stdout, &mut stderr);
    ExitCode::from(code)
}

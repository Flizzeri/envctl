//! `envctl-runner`: the root daemon that runs the commands Claude Code
//! spawns as `agent`. See `docs/workspace.md`, "The runner".
//!
//! With no arguments it serves. `--signal <n> --pgid <n>` and `--exec
//! --cwd <dir> -- <program> <args...>` are helper modes: the runner starts
//! its own binary with them, as the command's user, to signal a process
//! group and to start every command.
//! Linux only.

use std::process::ExitCode;

#[cfg(target_os = "linux")]
fn serve() -> ExitCode {
    use envctl_workspace::runner::{Config, GROUP, Runner, parse_group};

    let fail = |why: String| {
        eprintln!("envctl-runner: refused: {why}");
        ExitCode::from(1)
    };
    let group_file = match std::fs::read_to_string("/etc/group") {
        Ok(text) => text,
        Err(e) => return fail(format!("cannot read /etc/group ({e})")),
    };
    let run_gid = match parse_group(&group_file, GROUP) {
        Ok(gid) => gid,
        Err(e) => return fail(e.to_string()),
    };
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => return fail(format!("cannot find its own binary ({e})")),
    };
    let env = std::env::vars().collect();
    match Runner::start(Config::production(run_gid, env, exe)) {
        Ok(runner) => {
            if let Err(e) = envctl_workspace::runner::detach_stdio() {
                return fail(format!("cannot point stdin and stdout at /dev/null ({e})"));
            }
            runner.run();
            ExitCode::SUCCESS
        }
        Err(e) => fail(e.to_string()),
    }
}

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    use envctl_workspace::runner::{Mode, parse_mode, run_helper};

    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_mode(&args) {
        Err(why) => {
            eprintln!("envctl-runner: refused: {why}");
            ExitCode::from(2)
        }
        Ok(Mode::Serve) => serve(),
        Ok(mode) => ExitCode::from(u8::try_from(run_helper(&mode)).unwrap_or(1)),
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("envctl-runner runs only on Linux");
    ExitCode::from(1)
}

//! `envctl-own-file`: the `PostToolUse` hook that hands a file Claude Code
//! wrote back to `agent`, by copying it over itself.
//!
//! It always exits 0 and prints nothing to standard output, so it never
//! blocks the tool call. Why a file was left alone is one line on standard
//! error. Linux only: on other systems it does nothing.

use std::process::ExitCode;

#[cfg(target_os = "linux")]
fn run() {
    use std::os::fd::AsFd;
    use std::path::Path;
    use std::time::Duration;

    use envctl_workspace::input::read_limited;
    use envctl_workspace::own_file::{CLAUDE_UID, WORKSPACE_JSON, handle};

    const MAX_INPUT: usize = 32 << 20;
    const READ_TIME: Duration = Duration::from_secs(5);

    let outcome = match read_limited(std::io::stdin().as_fd(), MAX_INPUT, READ_TIME) {
        Ok(input) => {
            handle(&input, Path::new(WORKSPACE_JSON), CLAUDE_UID).map_err(|e| e.to_string())
        }
        Err(e) => Err(e.to_string()),
    };
    if let Err(why) = outcome {
        eprintln!(
            "envctl-own-file: left alone: {}",
            why.replace(['\n', '\r'], " ")
        );
    }
}

#[cfg(not(target_os = "linux"))]
fn run() {}

fn main() -> ExitCode {
    run();
    ExitCode::SUCCESS
}

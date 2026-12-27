//! `envctl-mcp-gate`: the `PreToolUse` hook for every MCP tool.
//!
//! Reads the hook's JSON on standard input (at most 1 MiB, within 5 s).
//! Exit 0 allows; exit 2 blocks, with one line on standard error for the
//! model. It writes nothing anywhere else.

use std::os::fd::AsFd;
use std::process::ExitCode;
use std::time::Duration;

use envctl_workspace::gate::{Decision, MAX_INPUT, decide};
use envctl_workspace::input::{ReadError, read_limited};

const READ_TIME: Duration = Duration::from_secs(5);

fn main() -> ExitCode {
    let decision = match read_limited(std::io::stdin().as_fd(), MAX_INPUT, READ_TIME) {
        Ok(input) => decide(&input),
        Err(e @ ReadError::TooLarge { .. }) => {
            Decision::Block(format!("envctl: gate {e}; blocked"))
        }
        Err(e) => Decision::Block(format!("envctl: gate cannot read its input ({e}); blocked")),
    };
    match decision {
        Decision::Allow => ExitCode::SUCCESS,
        Decision::Block(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}

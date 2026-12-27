//! `envctl-run`: the runner's client, Claude Code's `CLAUDE_CODE_SHELL_PREFIX`.
//! It sends its arguments, working folder, the allowed variables and its
//! three streams to the runner, and exits with the command's status. It
//! never runs anything itself: if the runner refuses or cannot be reached
//! it prints `envctl-run: refused: <what> (<why>)` and exits 126. Linux only.

use std::process::ExitCode;

use envctl_workspace::client::{ClientError, refusal_line};

fn refuse(error: &ClientError) -> ExitCode {
    eprintln!("{}", refusal_line(error));
    ExitCode::from(126)
}

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    use std::path::Path;

    use envctl_workspace::client::{SOCKET, request_from, run};

    let mut args = Vec::new();
    for arg in std::env::args_os().skip(1) {
        match arg.into_string() {
            Ok(arg) => args.push(arg),
            Err(_) => {
                return refuse(&ClientError::new(
                    "an argument is not valid UTF-8",
                    "the runner takes text only",
                ));
            }
        }
    }
    let cwd = match std::env::current_dir() {
        Ok(cwd) => match cwd.into_os_string().into_string() {
            Ok(cwd) => cwd,
            Err(_) => {
                return refuse(&ClientError::new(
                    "cannot use the working directory",
                    "its path is not valid UTF-8",
                ));
            }
        },
        Err(e) => {
            return refuse(&ClientError::new(
                "cannot determine the working directory",
                e.to_string(),
            ));
        }
    };
    let env = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
    let request = request_from(args, cwd, env);
    match run(Path::new(SOCKET), &request) {
        Ok(code) => ExitCode::from(u8::try_from(code & 0xff).unwrap_or(1)),
        Err(error) => refuse(&error),
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    refuse(&ClientError::new(
        "it cannot run here",
        "envctl-run runs only on Linux",
    ))
}

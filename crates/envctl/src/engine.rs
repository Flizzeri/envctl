//! Talking to the container engine, always through [`Runner`] so tests use
//! a fake. In phase 1 the only question is where the engine's socket is.
//! See "`envctl validate`" and "Engines" in `docs/cli.md`.

use envctl_config::Engine;
use serde::Deserialize;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// What a finished command printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub success: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("cannot start the command: {0}")]
    Spawn(std::io::Error),
    #[error("the command did not finish in time")]
    TimedOut,
}

/// Runs a program with a time limit.
pub trait Runner {
    /// Run `program` with `args`. If it has not finished after `limit`, it
    /// is killed and [`RunError::TimedOut`] is returned.
    fn run(&self, program: &str, args: &[&str], limit: Duration) -> Result<Output, RunError>;
}

/// The real thing: `std::process::Command`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

/// Most output kept from a command. The engine's answers are small.
const MAX_OUTPUT: u64 = 1024 * 1024;

fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            // A read error leaves what was read; the exit status decides.
            let _ = pipe.take(MAX_OUTPUT).read_to_end(&mut bytes);
        }
        let _ = tx.send(bytes);
    });
    rx
}

impl Runner for SystemRunner {
    fn run(&self, program: &str, args: &[&str], limit: Duration) -> Result<Output, RunError> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(RunError::Spawn)?;
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let deadline = Instant::now() + limit;
        let status = loop {
            match child.try_wait().map_err(RunError::Spawn)? {
                Some(status) => break status,
                None if Instant::now() >= deadline => {
                    // Kill it and reap it; the readers are left to end on
                    // their own, so a stray grandchild holding a pipe
                    // cannot hold us.
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(RunError::TimedOut);
                }
                None => thread::sleep(Duration::from_millis(10)),
            }
        };
        let collect = |rx: mpsc::Receiver<Vec<u8>>| {
            rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default()
        };
        Ok(Output {
            stdout: collect(stdout),
            stderr: collect(stderr),
            success: status.success(),
        })
    }
}

/// What the engine layer refused or could not do. Each says what and why.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(
        "podman did not answer `{command}`: {reason}; refused, because envctl cannot check the engine"
    )]
    NotAnswering { command: String, reason: String },
    #[error(
        "cannot read the output of `{command}`: {reason}; refused, because envctl does not guess what podman reported"
    )]
    BadOutput { command: String, reason: String },
    #[error(
        "podman is not rootless (`host.security.rootless` is false); refused, because envctl drives rootless Podman only"
    )]
    NotRootless,
    #[error("podman {found} is older than 5.0; refused, because envctl needs Podman 5.0 or later")]
    TooOld { found: String },
    #[error(
        "the Podman machine could not be read: {0}; refused, because envctl cannot tell which folders it shares"
    )]
    Machine(String),
    #[error(
        "{what} `{path}` is not an absolute path; refused, because `ssh` may run from anywhere, with another `PATH`"
    )]
    NotAbsolute { what: &'static str, path: String },
    #[error(
        "the bind mount `{host}` at {at} resolves to `{resolved}`, which is outside the Podman machine's shared folders ({shared}); refused, because the container could not see it"
    )]
    MountOutsideShared {
        at: String,
        host: String,
        resolved: String,
        shared: String,
    },
    #[error(
        "the state folder `{path}` is outside the Podman machine's shared folders ({shared}); refused, because the proxy's allow-list, the hidden notes and the redacted copies are mounted from it. The machine must share this folder: that means recreating it with `podman machine init --volume`, which envctl never does itself"
    )]
    StateOutsideShared { path: String, shared: String },
    #[error(
        "{kind} `{name}` exists but does not carry the labels `envctl.env={env}` and `envctl.managed=1`; refused, because envctl does not touch what it did not make"
    )]
    NotOurs {
        kind: String,
        name: String,
        env: String,
    },
    #[error("{what} `{value}` is refused, because {why}")]
    Unsafe {
        what: &'static str,
        value: String,
        why: &'static str,
    },
    #[error("the workspace needs {0}, which was not given; refused, because envctl does not guess")]
    MissingInput(String),
}

/// Run `podman` with `args` and return what it printed. A command that does
/// not start, does not finish in time or fails is [`EngineError::NotAnswering`].
pub fn ask_podman(
    runner: &dyn Runner,
    args: &[&str],
    limit: Duration,
) -> Result<Vec<u8>, EngineError> {
    let command = format!("podman {}", args.join(" "));
    let out = runner
        .run("podman", args, limit)
        .map_err(|e| EngineError::NotAnswering {
            command: command.clone(),
            reason: e.to_string(),
        })?;
    if out.success {
        return Ok(out.stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(EngineError::NotAnswering {
        command,
        reason: format!("it failed: {}", stderr.trim()),
    })
}

/// How long the engine gets to answer.
pub const ASK_LIMIT: Duration = Duration::from_secs(5);

/// One entry of `podman system connection list --format json`. Only the
/// fields used are read; podman's output is not envctl's configuration, so
/// extra fields are expected and ignored.
#[derive(Debug, Deserialize)]
struct Connection {
    #[serde(rename = "URI")]
    uri: String,
    #[serde(rename = "Default", default)]
    default: bool,
}

/// The socket of the engine's default connection, or `None` when it cannot
/// be told (validation then warns that the socket could not be checked).
/// A remote (`ssh://`) connection has no local socket and gives `None`.
pub fn engine_socket(engine: Engine, runner: &dyn Runner) -> Option<PathBuf> {
    match engine {
        // No socket query for Docker in phase 1.
        Engine::Docker => None,
        Engine::Podman => podman_socket(runner),
    }
}

fn podman_socket(runner: &dyn Runner) -> Option<PathBuf> {
    let out = runner
        .run(
            "podman",
            &["system", "connection", "list", "--format", "json"],
            ASK_LIMIT,
        )
        .ok()
        .filter(|o| o.success)?;
    let connections: Vec<Connection> = serde_json::from_slice(&out.stdout).ok()?;
    let default = connections.into_iter().find(|c| c.default)?;
    let path = PathBuf::from(default.uri.strip_prefix("unix://")?);
    // `unix://` followed by a relative path, or by nothing, is not a socket
    // that can be checked.
    (path.is_absolute() && path.parent().is_some()).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Canned answers, and a record of what was asked.
    struct Fake {
        answer: RefCell<Option<Result<Output, RunError>>>,
        calls: RefCell<Vec<(String, Vec<String>, Duration)>>,
    }

    impl Fake {
        fn new(answer: Result<Output, RunError>) -> Self {
            Self {
                answer: RefCell::new(Some(answer)),
                calls: RefCell::default(),
            }
        }

        fn says(stdout: &str) -> Self {
            Self::new(Ok(Output {
                stdout: stdout.as_bytes().to_vec(),
                stderr: vec![],
                success: true,
            }))
        }
    }

    impl Runner for Fake {
        fn run(&self, program: &str, args: &[&str], limit: Duration) -> Result<Output, RunError> {
            self.calls.borrow_mut().push((
                program.into(),
                args.iter().map(|a| (*a).into()).collect(),
                limit,
            ));
            self.answer
                .borrow_mut()
                .take()
                .unwrap_or(Err(RunError::TimedOut))
        }
    }

    /// The shape of `podman system connection list --format json` as the
    /// documentation gives it (and as podman 5 prints it): an array of
    /// objects with `Name`, `URI`, `Identity`, `IsMachine`, `Default` and
    /// `ReadWrite`. On Linux, rootless, the URI is a `unix://` path.
    const LINUX: &str = r#"[
        {"Name":"remote","URI":"ssh://core@127.0.0.1:2222/run/user/1000/podman/podman.sock","Identity":"/home/a/.ssh/id","IsMachine":false,"Default":false,"ReadWrite":true},
        {"Name":"local","URI":"unix:///run/user/1000/podman/podman.sock","Identity":"","IsMachine":false,"Default":true,"ReadWrite":true}
    ]"#;

    #[test]
    fn asks_podman_for_its_connections_with_a_five_second_limit() {
        let f = Fake::says(LINUX);
        let _ = engine_socket(Engine::Podman, &f);
        let calls = f.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "podman");
        assert_eq!(
            calls[0].1,
            ["system", "connection", "list", "--format", "json"]
        );
        assert_eq!(calls[0].2, Duration::from_secs(5));
    }

    #[test]
    fn the_default_unix_connection_gives_its_path() {
        let f = Fake::says(LINUX);
        assert_eq!(
            engine_socket(Engine::Podman, &f),
            Some(PathBuf::from("/run/user/1000/podman/podman.sock"))
        );
    }

    #[test]
    fn the_default_is_the_marked_one_not_the_first() {
        let json = r#"[
            {"Name":"a","URI":"unix:///first.sock","Default":false},
            {"Name":"b","URI":"unix:///second.sock","Default":true}
        ]"#;
        assert_eq!(
            engine_socket(Engine::Podman, &Fake::says(json)),
            Some(PathBuf::from("/second.sock"))
        );
    }

    #[test]
    fn an_ssh_default_gives_none() {
        let json = r#"[{"Name":"a","URI":"ssh://core@127.0.0.1:2222/run/user/1/podman/podman.sock","Default":true}]"#;
        assert_eq!(engine_socket(Engine::Podman, &Fake::says(json)), None);
    }

    #[test]
    fn no_default_connection_gives_none() {
        let json = r#"[{"Name":"a","URI":"unix:///a.sock","Default":false}]"#;
        assert_eq!(engine_socket(Engine::Podman, &Fake::says(json)), None);
        assert_eq!(engine_socket(Engine::Podman, &Fake::says("[]")), None);
    }

    #[test]
    fn a_relative_or_empty_unix_path_gives_none() {
        for uri in ["unix://rel.sock", "unix://", "unix:///"] {
            let json = format!(r#"[{{"Name":"a","URI":"{uri}","Default":true}}]"#);
            assert_eq!(
                engine_socket(Engine::Podman, &Fake::says(&json)),
                None,
                "{uri}"
            );
        }
    }

    #[test]
    fn a_timeout_gives_none() {
        let f = Fake::new(Err(RunError::TimedOut));
        assert_eq!(engine_socket(Engine::Podman, &f), None);
    }

    #[test]
    fn a_failure_to_start_gives_none() {
        let f = Fake::new(Err(RunError::Spawn(std::io::Error::other("no podman"))));
        assert_eq!(engine_socket(Engine::Podman, &f), None);
    }

    #[test]
    fn a_non_zero_exit_gives_none() {
        let f = Fake::new(Ok(Output {
            stdout: LINUX.as_bytes().to_vec(),
            stderr: b"boom".to_vec(),
            success: false,
        }));
        assert_eq!(engine_socket(Engine::Podman, &f), None);
    }

    #[test]
    fn bad_json_gives_none() {
        for bad in ["", "not json", "{}", r#"[{"Name":1}]"#] {
            assert_eq!(
                engine_socket(Engine::Podman, &Fake::says(bad)),
                None,
                "{bad}"
            );
        }
    }

    #[test]
    fn docker_has_no_socket_query_and_runs_nothing() {
        let f = Fake::says(LINUX);
        assert_eq!(engine_socket(Engine::Docker, &f), None);
        assert!(f.calls.borrow().is_empty());
    }

    #[test]
    fn the_system_runner_captures_output() {
        let o = SystemRunner
            .run("echo", &["hi"], Duration::from_secs(5))
            .unwrap();
        assert!(o.success);
        assert_eq!(o.stdout, b"hi\n");
    }

    #[test]
    fn the_system_runner_reports_failure_status() {
        let o = SystemRunner
            .run("false", &[], Duration::from_secs(5))
            .unwrap();
        assert!(!o.success);
    }

    #[test]
    fn the_system_runner_kills_a_command_that_outlasts_the_limit() {
        let start = std::time::Instant::now();
        let e = SystemRunner
            .run("sleep", &["30"], Duration::from_millis(100))
            .unwrap_err();
        assert!(matches!(e, RunError::TimedOut), "{e}");
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn the_system_runner_reports_a_missing_program() {
        let e = SystemRunner
            .run("envctl-no-such-program", &[], Duration::from_secs(1))
            .unwrap_err();
        assert!(matches!(e, RunError::Spawn(_)), "{e}");
    }
}

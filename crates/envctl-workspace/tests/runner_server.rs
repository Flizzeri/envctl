//! The runner against a real socket, with the server on a thread. Linux
//! only, and only as root (the tests switch uid for real): otherwise each
//! test prints a line and passes.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, IoSlice, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use envctl_workspace::protocol::{GATE_PATH, Identity, Request, encode_request, environment};
use envctl_workspace::runner::{
    Config, DirectSignaller, HelperSignaller, Ids, LOG_ARGV_MAX, Probe, Runner, probe_socket,
};
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};

const BIN: &str = env!("CARGO_BIN_EXE_envctl-runner");

macro_rules! need_root {
    () => {
        if !rustix::process::getuid().is_root() {
            eprintln!("skipping: not root");
            return;
        }
    };
}

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
    socket: PathBuf,
    log: PathBuf,
    work: PathBuf,
    config: Config,
}

fn proxy_env() -> BTreeMap<String, String> {
    [
        ("HTTPS_PROXY", "http://envctl-proxy:3128"),
        ("NO_PROXY", "localhost"),
        ("SECRET_RUNNER_VAR", "must-not-pass"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

fn config_in(root: &Path) -> Config {
    Config {
        run_dir: root.join("run"),
        socket: root.join("run/runner.sock"),
        log: root.join("run/runner.log"),
        run_gid: 1002,
        run_dir_owner: 0,
        peer_uid: 0,
        agent: Ids {
            uid: 1000,
            gid: 1000,
        },
        hook: Ids {
            uid: 1003,
            gid: 1003,
        },
        max_connections: 64,
        request_timeout: Duration::from_secs(10),
        kill_grace: Duration::from_secs(1),
        env: proxy_env(),
        helper: BIN.into(),
        signaller: Arc::new(DirectSignaller),
    }
}

fn base() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    chmod(&root, 0o755);
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    chmod(&work, 0o755);
    // Where the command, which runs as `agent`, may write.
    let shared = root.join("shared");
    std::fs::create_dir(&shared).unwrap();
    chmod(&shared, 0o777);
    (dir, root, work)
}

fn fixture() -> Fx {
    fixture_with(|_| {})
}

fn fixture_with(tweak: impl FnOnce(&mut Config)) -> Fx {
    let (dir, root, work) = base();
    let mut config = config_in(&root);
    tweak(&mut config);
    let runner = match Runner::start(config.clone()) {
        Ok(runner) => runner,
        Err(e) => panic!("the runner did not start: {e}"),
    };
    thread::spawn(move || runner.run());
    Fx {
        socket: config.socket.clone(),
        log: config.log.clone(),
        _dir: dir,
        root,
        work,
        config,
    }
}

fn start_error(config: Config) -> String {
    match Runner::start(config) {
        Ok(_) => panic!("the runner started, but should have refused"),
        Err(e) => e.to_string(),
    }
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Io {
    stdin: File,
    stdout: File,
    stderr: File,
    out: PathBuf,
    err: PathBuf,
}

impl Io {
    fn new(fx: &Fx, stdin_text: &str) -> Io {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = |what: &str| fx.root.join(format!("{what}-{n}"));
        let (inp, out, err) = (path("in"), path("out"), path("err"));
        std::fs::write(&inp, stdin_text).unwrap();
        Io {
            stdin: File::open(&inp).unwrap(),
            stdout: File::create(&out).unwrap(),
            stderr: File::create(&err).unwrap(),
            out,
            err,
        }
    }

    fn fds(&self) -> [BorrowedFd<'_>; 3] {
        [self.stdin.as_fd(), self.stdout.as_fd(), self.stderr.as_fd()]
    }

    fn stdout(&self) -> String {
        std::fs::read_to_string(&self.out).unwrap()
    }

    fn stderr(&self) -> String {
        std::fs::read_to_string(&self.err).unwrap()
    }
}

fn send_with_fds(stream: &UnixStream, bytes: &[u8], fds: &[BorrowedFd<'_>]) {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !fds.is_empty() {
        assert!(control.push(SendAncillaryMessage::ScmRights(fds)));
    }
    sendmsg(
        stream,
        &[IoSlice::new(bytes)],
        &mut control,
        SendFlags::empty(),
    )
    .unwrap();
}

fn connect(fx: &Fx) -> UnixStream {
    let stream = UnixStream::connect(&fx.socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream
}

fn request(argv: &[&str], cwd: &Path, env: &[(&str, &str)]) -> Request {
    Request {
        argv: argv.iter().map(|a| a.to_string()).collect(),
        cwd: cwd.to_str().unwrap().to_string(),
        env: env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    }
}

fn submit(fx: &Fx, req: &Request, io: &Io) -> UnixStream {
    let stream = connect(fx);
    send_with_fds(&stream, &encode_request(req).unwrap(), &io.fds());
    stream
}

fn reply_line(stream: &UnixStream) -> String {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    line.trim_end().to_string()
}

/// Runs a command to the end; returns the reply, stdout and stderr.
fn exec(fx: &Fx, argv: &[&str], env: &[(&str, &str)]) -> (String, String, String) {
    let io = Io::new(fx, "");
    let stream = submit(fx, &request(argv, &fx.work, env), &io);
    let reply = reply_line(&stream);
    (reply, io.stdout(), io.stderr())
}

/// A raw send of `bytes` with `fds_count` descriptors; returns the reply.
fn raw(fx: &Fx, bytes: &[u8], fds_count: usize) -> String {
    let io = Io::new(fx, "");
    let stream = connect(fx);
    let fds = io.fds();
    send_with_fds(&stream, bytes, &fds[..fds_count]);
    reply_line(&stream)
}

fn framed(body: &[u8]) -> Vec<u8> {
    let mut out = (body.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(body);
    out
}

fn wait_for(what: &str, secs: u64, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(25));
    }
}

fn is_alive(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => false,
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .and_then(|rest| rest.trim_start().chars().next())
            .is_some_and(|state| state != 'Z'),
    }
}

fn read_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

// ---- who runs it, and how ----

#[test]
fn a_command_runs_as_agent_with_exactly_its_group() {
    need_root!();
    let fx = fixture();
    let (reply, out, _) = exec(&fx, &["id -u; id -G"], &[]);
    assert_eq!(reply, "EXIT 0");
    assert_eq!(out, "1000\n1000\n");
}

#[test]
fn the_gate_path_runs_as_the_hook_user() {
    need_root!();
    let gate = Path::new(GATE_PATH);
    if gate.exists() {
        eprintln!("skipping: {GATE_PATH} exists");
        return;
    }
    std::fs::create_dir_all(gate.parent().unwrap()).unwrap();
    std::fs::write(gate, "#!/bin/sh\nid -u\nid -G\n").unwrap();
    chmod(gate, 0o755);
    let fx = fixture();
    let (reply, out, _) = exec(&fx, &[GATE_PATH], &[]);
    let _ = std::fs::remove_file(gate);
    assert_eq!(reply, "EXIT 0");
    assert_eq!(out, "1003\n1003\n");
}

#[test]
fn several_strings_run_as_a_program_with_arguments() {
    need_root!();
    let fx = fixture();
    let (reply, out, _) = exec(&fx, &["echo", "a  b", "$HOME"], &[]);
    assert_eq!(reply, "EXIT 0");
    assert_eq!(out, "a  b $HOME\n");
}

#[test]
fn the_umask_is_002() {
    need_root!();
    let fx = fixture();
    let (_, out, _) = exec(&fx, &["umask"], &[]);
    assert_eq!(out, "0002\n");
}

#[test]
fn the_working_folder_is_honoured() {
    need_root!();
    let fx = fixture();
    let (reply, out, _) = exec(&fx, &["pwd"], &[]);
    assert_eq!(reply, "EXIT 0");
    assert_eq!(
        out.trim_end(),
        fx.work.canonicalize().unwrap().to_str().unwrap()
    );
}

#[test]
fn a_folder_the_user_cannot_enter_is_refused_and_nothing_runs() {
    need_root!();
    let fx = fixture();
    let locked = fx.root.join("locked");
    std::fs::create_dir(&locked).unwrap();
    chmod(&locked, 0o700);
    let io = Io::new(&fx, "");
    let marker = fx.root.join("shared").join("ran");
    let cmd = format!("touch {}", marker.display());
    let stream = submit(&fx, &request(&[&cmd], &locked, &[]), &io);
    assert_eq!(reply_line(&stream), "EXIT 126");
    assert!(
        io.stderr()
            .starts_with("envctl-run: refused: cannot enter "),
        "{}",
        io.stderr()
    );
    assert!(io.stderr().contains(" as agent ("), "{}", io.stderr());
    assert!(!marker.exists());
    // The same command in a folder the user can enter does run.
    let ok = submit(&fx, &request(&[&cmd], &fx.work, &[]), &Io::new(&fx, ""));
    assert_eq!(reply_line(&ok), "EXIT 0");
    assert!(marker.exists());
}

#[test]
fn a_symlink_made_after_the_request_cannot_take_the_command_into_a_root_only_folder() {
    need_root!();
    let fx = fixture();
    let secret = fx.root.join("rootonly");
    std::fs::create_dir(&secret).unwrap();
    chmod(&secret, 0o700);
    let link = fx.root.join("shared").join("link");
    let marker = fx.root.join("shared").join("ran-link");
    let cmd = format!("touch {}", marker.display());
    // The request names the link while it is still a harmless folder...
    std::fs::create_dir(&link).unwrap();
    let req = request(&[&cmd], &link, &[]);
    // ...and the link is swapped before the runner acts on it.
    std::fs::remove_dir(&link).unwrap();
    std::os::unix::fs::symlink(&secret, &link).unwrap();
    let io = Io::new(&fx, "");
    let stream = submit(&fx, &req, &io);
    assert_eq!(reply_line(&stream), "EXIT 126");
    assert!(io.stderr().contains("cannot enter"), "{}", io.stderr());
    assert!(!marker.exists());
}

#[test]
fn the_exec_mode_refuses_to_run_as_root() {
    need_root!();
    let marker = std::env::temp_dir().join(format!("exec-root-{}", std::process::id()));
    let out = Command::new(BIN)
        .args(["--exec", "--cwd", "/", "--", "touch"])
        .arg(&marker)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(126));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("root"), "{err}");
    assert!(!marker.exists());
}

#[test]
fn a_command_that_cannot_start_is_refused_with_the_user_named() {
    need_root!();
    let fx = fixture();
    let (reply, _, err) = exec(&fx, &["/nonexistent/program", "x"], &[]);
    assert_eq!(reply, "EXIT 126");
    assert!(
        err.starts_with("envctl-run: refused: cannot start the command as agent ("),
        "{err}"
    );
}

#[test]
fn only_the_allowed_environment_reaches_the_command() {
    need_root!();
    let fx = fixture();
    let env = [
        ("CLAUDE_CODE_OAUTH_TOKEN", "sk-secret"),
        ("LD_PRELOAD", "/evil.so"),
        ("TERM", "xterm"),
        ("GIT_EDITOR", "true"),
    ];
    let (reply, out, _) = exec(&fx, &["env", "-u", "NOSUCHVAR"], &env);
    assert_eq!(reply, "EXIT 0");
    assert!(
        !out.contains("sk-secret") && !out.contains("CLAUDE_CODE"),
        "{out}"
    );
    assert!(
        !out.contains("LD_PRELOAD") && !out.contains("evil"),
        "{out}"
    );
    assert!(!out.contains("must-not-pass"), "{out}");
    let got: BTreeMap<String, String> = out
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let sent = request(&["env"], &fx.work, &env).env;
    assert_eq!(got, environment(Identity::Agent, &sent, &fx.config.env));
}

#[test]
fn the_clients_stdin_stdout_and_stderr_are_the_commands() {
    need_root!();
    let fx = fixture();
    let io = Io::new(&fx, "from the client\n");
    let stream = submit(
        &fx,
        &request(&["cat; echo to-stderr >&2"], &fx.work, &[]),
        &io,
    );
    assert_eq!(reply_line(&stream), "EXIT 0");
    assert_eq!(io.stdout(), "from the client\n");
    assert_eq!(io.stderr(), "to-stderr\n");
}

// ---- the exit status ----

#[test]
fn the_exit_code_passes_through() {
    need_root!();
    let fx = fixture();
    assert_eq!(exec(&fx, &["exit 7"], &[]).0, "EXIT 7");
    assert_eq!(exec(&fx, &["true"], &[]).0, "EXIT 0");
}

#[test]
fn a_command_killed_by_term_gives_143() {
    need_root!();
    let fx = fixture();
    assert_eq!(exec(&fx, &["kill -TERM $$"], &[]).0, "EXIT 143");
}

// ---- signals ----

#[test]
fn sig_2_reaches_the_command_and_sig_9_is_ignored() {
    need_root!();
    let fx = fixture();
    let io = Io::new(&fx, "");
    let script = "trap 'echo got-int; exit 5' INT; echo ready; while :; do sleep 0.1; done";
    let mut stream = submit(&fx, &request(&[script], &fx.work, &[]), &io);
    wait_for("the command to be ready", 10, || {
        io.stdout().contains("ready")
    });
    stream.write_all(b"SIG 9\n").unwrap();
    thread::sleep(Duration::from_millis(400));
    assert!(!io.stdout().contains("got-int"));
    stream.write_all(b"SIG 2\n").unwrap();
    assert_eq!(reply_line(&stream), "EXIT 5");
    assert!(io.stdout().contains("got-int"));
}

#[test]
fn sig_9_alone_does_not_end_the_command() {
    need_root!();
    let fx = fixture();
    let io = Io::new(&fx, "");
    let mut stream = submit(&fx, &request(&["sleep 1; echo done"], &fx.work, &[]), &io);
    stream.write_all(b"SIG 9\nSIG 3\nSIG nonsense\n").unwrap();
    assert_eq!(reply_line(&stream), "EXIT 0");
    assert_eq!(io.stdout(), "done\n");
}

fn closing_the_client_kills_a_sleep(fx: &Fx) {
    let io = Io::new(fx, "");
    let pidfile = fx.root.join("shared").join("sleep.pid");
    let script = format!("echo $$ > {}; exec sleep 100", pidfile.display());
    let stream = submit(fx, &request(&[&script], &fx.work, &[]), &io);
    wait_for("the pid", 10, || read_pid(&pidfile).is_some());
    let pid = read_pid(&pidfile).unwrap();
    assert!(is_alive(pid));
    let started = Instant::now();
    drop(stream);
    wait_for("the sleep to die", 6, || !is_alive(pid));
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[test]
fn the_client_closing_kills_the_command() {
    need_root!();
    closing_the_client_kills_a_sleep(&fixture());
}

#[test]
fn the_runner_signals_as_the_commands_user_through_its_helper() {
    need_root!();
    let fx = fixture_with(|c| c.signaller = Arc::new(HelperSignaller { exe: BIN.into() }));
    closing_the_client_kills_a_sleep(&fx);
}

#[test]
fn a_command_that_ignores_term_is_killed_after_the_grace() {
    need_root!();
    let fx = fixture();
    let io = Io::new(&fx, "");
    let pidfile = fx.root.join("shared").join("stubborn.pid");
    let script = format!(
        "trap '' TERM; echo $$ > {}; while :; do sleep 0.1; done",
        pidfile.display()
    );
    let stream = submit(&fx, &request(&[&script], &fx.work, &[]), &io);
    wait_for("the pid", 10, || read_pid(&pidfile).is_some());
    let pid = read_pid(&pidfile).unwrap();
    drop(stream);
    thread::sleep(Duration::from_millis(300));
    assert!(is_alive(pid), "it should survive TERM");
    wait_for("the KILL after the grace", 6, || !is_alive(pid));
}

#[test]
fn an_orphaned_child_is_killed_when_the_command_ends_after_the_client_left() {
    need_root!();
    // A long grace, so only "the command ended after the client left" can
    // be what kills the orphan.
    let fx = fixture_with(|c| c.kill_grace = Duration::from_secs(60));
    let io = Io::new(&fx, "");
    let pidfile = fx.root.join("shared").join("orphan.pid");
    let script = format!(
        "(trap '' TERM; exec sleep 100) & echo $! > {}; trap 'exit 0' TERM; wait",
        pidfile.display()
    );
    let stream = submit(&fx, &request(&[&script], &fx.work, &[]), &io);
    wait_for("the pid", 10, || read_pid(&pidfile).is_some());
    let pid = read_pid(&pidfile).unwrap();
    thread::sleep(Duration::from_millis(300));
    assert!(is_alive(pid));
    drop(stream);
    wait_for("the orphan to be killed", 6, || !is_alive(pid));
}

// ---- requests that are refused ----

#[test]
fn each_malformed_request_is_refused_with_its_own_reason() {
    need_root!();
    let fx = fixture();
    let good = |body: &str| framed(body.as_bytes());
    let cases: Vec<(&str, Vec<u8>, usize, &str)> = vec![
        (
            "no fds",
            good(r#"{"argv":["true"],"cwd":"/","env":{}}"#),
            0,
            "expected 3 file descriptors, got 0",
        ),
        (
            "two fds",
            good(r#"{"argv":["true"],"cwd":"/","env":{}}"#),
            2,
            "expected 3 file descriptors, got 2",
        ),
        (
            "over 1 MiB",
            (2u32 << 20).to_be_bytes().to_vec(),
            3,
            "request too large",
        ),
        ("not JSON", good("this is not json"), 3, "not valid JSON"),
        (
            "other fields",
            good(r#"{"argv":["true"],"cwd":"/","env":{},"x":1}"#),
            3,
            "malformed request",
        ),
        (
            "empty argv",
            good(r#"{"argv":[],"cwd":"/","env":{}}"#),
            3,
            "argv is empty",
        ),
        (
            "relative cwd",
            good(r#"{"argv":["true"],"cwd":"work","env":{}}"#),
            3,
            "cwd must be an absolute path",
        ),
        (
            "NUL",
            good("{\"argv\":[\"a\\u0000b\"],\"cwd\":\"/\",\"env\":{}}"),
            3,
            "NUL",
        ),
    ];
    for (name, bytes, fds, reason) in cases {
        let reply = raw(&fx, &bytes, fds);
        assert!(reply.starts_with("REFUSED "), "{name}: {reply}");
        assert!(reply.contains(reason), "{name}: {reply}");
    }
}

#[test]
fn an_incomplete_request_times_out() {
    need_root!();
    let fx = fixture_with(|c| c.request_timeout = Duration::from_millis(300));
    let started = Instant::now();
    // The header promises 100 bytes; none come.
    let reply = raw(&fx, &100u32.to_be_bytes(), 3);
    assert!(reply.starts_with("REFUSED "), "{reply}");
    assert!(reply.contains("not complete within"), "{reply}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_request_cut_short_by_the_client_is_refused() {
    need_root!();
    let fx = fixture();
    let io = Io::new(&fx, "");
    let stream = connect(&fx);
    let mut bytes = 100u32.to_be_bytes().to_vec();
    bytes.extend_from_slice(b"{\"argv\"");
    send_with_fds(&stream, &bytes, &io.fds());
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let reply = reply_line(&stream);
    assert!(reply.starts_with("REFUSED "), "{reply}");
}

// ---- who may connect ----

#[test]
fn peer_child() {
    // Not a test: the child process of `a_peer_with_another_uid_is_refused...`.
    let Ok(socket) = std::env::var("ENVCTL_TEST_PEER_SOCKET") else {
        return;
    };
    let stream = UnixStream::connect(socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    // Nothing is sent: the reply must come anyway.
    println!("PEER-REPLY:{}", reply_line(&stream));
}

#[test]
fn a_peer_with_another_uid_is_refused_before_anything_is_read() {
    need_root!();
    let fx = fixture();
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "peer_child", "--nocapture"])
        .env("ENVCTL_TEST_PEER_SOCKET", &fx.socket)
        .uid(1002)
        .gid(1002)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let reply = text
        .lines()
        .find_map(|l| l.strip_prefix("PEER-REPLY:"))
        .unwrap_or_else(|| {
            panic!(
                "no reply from the child: {text} {}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
    assert!(reply.starts_with("REFUSED "), "{reply}");
    assert!(reply.contains("1002"), "{reply}");
    let log = std::fs::read_to_string(&fx.log).unwrap();
    assert!(
        log.contains("peer uid 1002") && log.contains("status=refused"),
        "{log}"
    );
}

#[test]
fn the_65th_connection_is_refused_with_a_reason() {
    need_root!();
    let fx = fixture_with(|c| c.request_timeout = Duration::from_secs(60));
    let held: Vec<UnixStream> = (0..64).map(|_| connect(&fx)).collect();
    let extra = connect(&fx);
    let reply = reply_line(&extra);
    assert!(reply.starts_with("REFUSED "), "{reply}");
    assert!(reply.contains("too many"), "{reply}");
    drop(held);
}

// ---- the log ----

#[test]
fn the_log_names_the_user_the_gate_and_other_commands_ran_as() {
    need_root!();
    let fx = fixture();
    // Whether the gate's file exists in the fixture does not matter: the user
    // is chosen from the request before anything starts.
    let _ = exec(&fx, &["/usr/local/libexec/envctl-mcp-gate"], &[]);
    let _ = exec(&fx, &["true"], &[]);
    let log = std::fs::read_to_string(&fx.log).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2, "{log}");
    assert!(lines[0].contains(" as=envctl-hook argv="), "{log}");
    assert!(lines[1].contains(" as=agent argv="), "{log}");
}

#[test]
fn the_log_has_one_line_per_request_and_cuts_a_long_command() {
    need_root!();
    let fx = fixture();
    let long = "x".repeat(600);
    assert_eq!(exec(&fx, &["echo", &long], &[]).0, "EXIT 0");
    assert!(exec(&fx, &["exit 4"], &[]).0.starts_with("EXIT 4"));
    assert!(raw(&fx, &framed(b"nope"), 3).starts_with("REFUSED "));
    let log = std::fs::read_to_string(&fx.log).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 3, "{log}");
    assert!(
        lines[2].contains(" as=- "),
        "a refused request has no user: {log}"
    );
    assert!(
        lines[0].contains(" peer uid 0 as=agent argv=") && lines[0].ends_with("status=0"),
        "{log}"
    );
    let argv = lines[0]
        .split(" argv=")
        .nth(1)
        .unwrap()
        .split(" cwd=")
        .next()
        .unwrap();
    assert_eq!(argv.len(), LOG_ARGV_MAX);
    assert!(
        lines[0].contains(&format!("cwd={:?}", fx.work.to_str().unwrap())),
        "{log}"
    );
    assert!(lines[1].ends_with("status=4"), "{log}");
    assert!(lines[2].contains("status=refused: "), "{log}");
}

// ---- start-up ----

#[test]
fn start_up_creates_the_folder_the_socket_and_the_log_with_their_modes() {
    need_root!();
    let fx = fixture();
    let dir = std::fs::metadata(&fx.config.run_dir).unwrap();
    assert_eq!(
        (dir.uid(), dir.gid(), dir.mode() & 0o7777),
        (0, 1002, 0o750)
    );
    let sock = std::fs::metadata(&fx.socket).unwrap();
    assert_eq!(
        (sock.uid(), sock.gid(), sock.mode() & 0o7777),
        (0, 1002, 0o660)
    );
    let log = std::fs::metadata(&fx.log).unwrap();
    assert_eq!((log.uid(), log.mode() & 0o7777), (0, 0o600));
}

fn precreate_run_dir(config: &Config, mode: u32) {
    std::fs::create_dir(&config.run_dir).unwrap();
    rustix::fs::chown(
        &config.run_dir,
        Some(rustix::fs::Uid::from_raw(0)),
        Some(rustix::fs::Gid::from_raw(1002)),
    )
    .unwrap();
    chmod(&config.run_dir, mode);
}

#[test]
fn a_stale_socket_is_replaced() {
    need_root!();
    let (_dir, root, work) = base();
    let config = config_in(&root);
    precreate_run_dir(&config, 0o750);
    drop(UnixListener::bind(&config.socket).unwrap());
    assert!(config.socket.exists());
    let runner = Runner::start(config.clone()).unwrap_or_else(|e| panic!("{e}"));
    thread::spawn(move || runner.run());
    let fx = Fx {
        _dir,
        socket: config.socket.clone(),
        log: config.log.clone(),
        root,
        work,
        config,
    };
    assert_eq!(exec(&fx, &["true"], &[]).0, "EXIT 0");
}

#[test]
fn start_up_refuses_a_run_folder_with_the_wrong_mode() {
    need_root!();
    let (_dir, root, _) = base();
    let config = config_in(&root);
    precreate_run_dir(&config, 0o755);
    let why = start_error(config);
    assert!(why.contains("mode"), "{why}");
}

#[test]
fn start_up_refuses_a_run_folder_that_is_a_symlink() {
    need_root!();
    let (_dir, root, _) = base();
    let config = config_in(&root);
    let real = root.join("real");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &config.run_dir).unwrap();
    let why = start_error(config);
    assert!(why.contains("symbolic link"), "{why}");
}

#[test]
fn start_up_refuses_a_non_socket_where_the_socket_goes() {
    need_root!();
    let (_dir, root, _) = base();
    let config = config_in(&root);
    precreate_run_dir(&config, 0o750);
    std::fs::write(&config.socket, "precious").unwrap();
    let why = start_error(config.clone());
    assert!(why.contains("not a socket"), "{why}");
    assert_eq!(std::fs::read_to_string(&config.socket).unwrap(), "precious");
}

#[test]
fn a_second_runner_is_refused_and_the_first_keeps_serving() {
    need_root!();
    let fx = fixture();
    let before = std::fs::metadata(&fx.socket).unwrap().ino();
    let why = start_error(fx.config.clone());
    assert_eq!(
        why,
        format!("a runner is already listening on {}", fx.socket.display())
    );
    assert_eq!(std::fs::metadata(&fx.socket).unwrap().ino(), before);
    assert_eq!(exec(&fx, &["true"], &[]).0, "EXIT 0");
}

#[test]
fn a_probe_is_seen_and_the_server_keeps_serving() {
    need_root!();
    let fx = fixture();
    assert_eq!(probe_socket(&fx.socket), Probe::Listening);
    assert_eq!(probe_socket(&fx.socket), Probe::Listening);
    assert_eq!(exec(&fx, &["true"], &[]).0, "EXIT 0");
}

#[test]
fn a_probe_from_another_uid_is_refused_and_logged_and_the_server_keeps_serving() {
    need_root!();
    let fx = fixture_with(|c| c.peer_uid = 4242);
    assert_eq!(probe_socket(&fx.socket), Probe::Listening);
    wait_for("the refusal in the log", 5, || {
        std::fs::read_to_string(&fx.log).is_ok_and(|l| l.contains("is not allowed"))
    });
}

// ---- what std does with supplementary groups ----

#[test]
fn groups_child() {
    // Not a test: the child process of `std_drops_supplementary_groups...`.
    if std::env::var("ENVCTL_TEST_GROUPS_CHILD").is_err() {
        return;
    }
    let id = |uid: Option<u32>| {
        let mut cmd = Command::new("id");
        cmd.arg("-G");
        if let Some(uid) = uid {
            cmd.uid(uid).gid(uid);
        }
        String::from_utf8(cmd.output().unwrap().stdout).unwrap()
    };
    println!("OWN:{}", id(None).trim());
    println!("DROPPED:{}", id(Some(1000)).trim());
}

#[test]
fn std_drops_supplementary_groups_when_it_sets_the_uid_as_root() {
    need_root!();
    let out = match Command::new("setpriv")
        .args(["--groups", "5,6", "--"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "groups_child", "--nocapture"])
        .env("ENVCTL_TEST_GROUPS_CHILD", "1")
        .output()
    {
        Ok(out) => out,
        Err(e) => {
            eprintln!("skipping: no setpriv ({e})");
            return;
        }
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name))
            .unwrap_or_else(|| panic!("no {name} line: {text}"))
            .to_string()
    };
    let own = field("OWN:");
    assert!(
        own.split(' ').any(|g| g == "5") && own.split(' ').any(|g| g == "6"),
        "{own}"
    );
    assert_eq!(field("DROPPED:"), "1000");
    let mut sink = String::new();
    let _ = std::io::empty().read_to_string(&mut sink);
}

// ---- the runner's own stdin and stdout ----

#[test]
fn detach_child() {
    // Not a test: the child process of `the_runner_points_stdin_and_stdout_at_dev_null`.
    if std::env::var("ENVCTL_TEST_DETACH_CHILD").is_err() {
        return;
    }
    envctl_workspace::runner::detach_stdio().unwrap();
    println!("leaked to stdout");
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).unwrap();
    eprintln!("STDIN-LEN:{}", input.len());
}

#[test]
fn the_runner_points_stdin_and_stdout_at_dev_null() {
    use std::process::Stdio;
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "detach_child", "--nocapture"])
        .env("ENVCTL_TEST_DETACH_CHILD", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"data").unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stdout.contains("leaked"),
        "stdout was not detached: {stdout}"
    );
    assert!(
        stderr.contains("STDIN-LEN:0"),
        "stdin was not detached: {stderr}"
    );
}

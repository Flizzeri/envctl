//! The server: start-up and the connections. Linux only.

use std::fs::File;
use std::io::{IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::net::sockopt::socket_peercred;
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, recvmsg};
use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

use super::utc_timestamp;
use super::{Config, DirInfo, Ids, Probe, Sig, StartError, check_run_dir, log_line, probe_socket};
use crate::protocol::{
    Refusal, Reply, Request, command_line, decode_length, environment, parse_control,
    parse_request, runs_as,
};

/// The most control-line bytes held while waiting for a newline.
const MAX_CONTROL_LINE: usize = 4096;

struct Shared {
    config: Config,
    log: Mutex<File>,
    active: AtomicUsize,
}

impl Shared {
    fn log(&self, peer_uid: u32, user: Option<&str>, argv: &[String], cwd: &str, status: &str) {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let line = log_line(&utc_timestamp(secs), peer_uid, user, argv, cwd, status);
        let mut file = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        // A log that cannot be written must not stop the runner.
        let _ = file.write_all(line.as_bytes());
    }
}

/// Counts a connection while it lives.
struct Slot(Arc<Shared>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A started runner: the folder, the socket and the log are ready.
pub struct Runner {
    listener: UnixListener,
    shared: Arc<Shared>,
}

fn start_error<T>(why: String) -> Result<T, StartError> {
    Err(StartError(why))
}

fn prepare_run_dir(config: &Config) -> Result<(), StartError> {
    let dir = &config.run_dir;
    match std::fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .mode(0o750)
                .create(dir)
                .map_err(|e| StartError(format!("cannot create {} ({e})", dir.display())))?;
            rustix::fs::chown(
                dir,
                Some(rustix::fs::Uid::from_raw(config.run_dir_owner)),
                Some(rustix::fs::Gid::from_raw(config.run_gid)),
            )
            .map_err(|e| StartError(format!("cannot give {} its owner ({e})", dir.display())))?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o750)).map_err(|e| {
                StartError(format!("cannot set the mode of {} ({e})", dir.display()))
            })?;
        }
        Err(e) => return start_error(format!("cannot look at {} ({e})", dir.display())),
    }
    // Checked after creating too, so what is used is what was verified.
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|e| StartError(format!("cannot look at {} ({e})", dir.display())))?;
    check_run_dir(
        dir,
        &DirInfo::from_metadata(&meta),
        config.run_dir_owner,
        config.run_gid,
    )
}

fn clear_stale_socket(config: &Config) -> Result<(), StartError> {
    let path = &config.socket;
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => match probe_socket(path) {
            Probe::Listening => start_error(format!(
                "a runner is already listening on {}",
                path.display()
            )),
            Probe::NotListening => std::fs::remove_file(path).map_err(|e| {
                StartError(format!(
                    "cannot remove the stale socket {} ({e})",
                    path.display()
                ))
            }),
            Probe::Failed(why) => start_error(format!(
                "cannot tell whether a runner is listening on {} ({why}); left it alone",
                path.display()
            )),
        },
        Ok(_) => start_error(format!(
            "{} exists and is not a socket; refused to start, because it would be replaced",
            path.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => start_error(format!("cannot look at {} ({e})", path.display())),
    }
}

impl Runner {
    /// Checks and prepares everything, binds the socket and opens the log.
    ///
    /// The umask is set to 002 here, once, for the runner and so for every
    /// command. The socket is bound inside the run folder, which only root
    /// and `envctl-run` can enter, and set to `root:envctl-run`, 0660 at
    /// once.
    pub fn start(config: Config) -> Result<Runner, StartError> {
        rustix::process::umask(rustix::fs::Mode::from_bits_truncate(0o002));
        prepare_run_dir(&config)?;
        clear_stale_socket(&config)?;
        let listener = UnixListener::bind(&config.socket)
            .map_err(|e| StartError(format!("cannot bind {} ({e})", config.socket.display())))?;
        rustix::fs::chown(
            &config.socket,
            Some(rustix::fs::Uid::from_raw(config.run_dir_owner)),
            Some(rustix::fs::Gid::from_raw(config.run_gid)),
        )
        .map_err(|e| StartError(format!("cannot give the socket its group ({e})")))?;
        std::fs::set_permissions(&config.socket, std::fs::Permissions::from_mode(0o660))
            .map_err(|e| StartError(format!("cannot set the mode of the socket ({e})")))?;
        let log = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&config.log)
            .map_err(|e| {
                StartError(format!(
                    "cannot open the log {} ({e})",
                    config.log.display()
                ))
            })?;
        log.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| StartError(format!("cannot set the mode of the log ({e})")))?;
        Ok(Runner {
            listener,
            shared: Arc::new(Shared {
                config,
                log: Mutex::new(log),
                active: AtomicUsize::new(0),
            }),
        })
    }

    /// Serves connections for ever.
    pub fn run(self) {
        for conn in self.listener.incoming() {
            match conn {
                Ok(conn) => accept(&self.shared, conn),
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        }
    }
}

/// Decides, on the accepting thread and without reading anything, whether
/// a connection is served; if so, it gets a thread.
fn accept(shared: &Arc<Shared>, conn: UnixStream) {
    let config = &shared.config;
    let peer_uid = match socket_peercred(&conn) {
        Ok(cred) => cred.uid.as_raw(),
        Err(e) => {
            refuse_now(
                shared,
                &conn,
                u32::MAX,
                format!("cannot read the peer's credentials ({e})"),
            );
            return;
        }
    };
    if peer_uid != config.peer_uid {
        refuse_now(
            shared,
            &conn,
            peer_uid,
            format!(
                "peer uid {peer_uid} is not allowed (only uid {})",
                config.peer_uid
            ),
        );
        return;
    }
    if shared.active.fetch_add(1, Ordering::SeqCst) >= config.max_connections {
        shared.active.fetch_sub(1, Ordering::SeqCst);
        refuse_now(
            shared,
            &conn,
            peer_uid,
            format!(
                "too many connections (at most {} at once)",
                config.max_connections
            ),
        );
        return;
    }
    let slot = Slot(Arc::clone(shared));
    let for_thread = Arc::clone(shared);
    let spawned = thread::Builder::new().spawn({
        let conn = conn.try_clone();
        move || {
            let _slot = slot;
            if let Ok(conn) = conn {
                handle(&for_thread, &conn, peer_uid);
            }
        }
    });
    if spawned.is_err() {
        refuse_now(
            shared,
            &conn,
            peer_uid,
            "cannot start a thread for the connection".to_string(),
        );
    }
}

fn refuse_now(shared: &Shared, conn: &UnixStream, peer_uid: u32, why: String) {
    shared.log(peer_uid, None, &[], "", &format!("refused: {why}"));
    // Never wait on a peer that does not read.
    let _ = conn.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = (&*conn).write_all(Reply::Refused(why).render().as_bytes());
}

fn handle(shared: &Shared, conn: &UnixStream, peer_uid: u32) {
    let mut argv = Vec::new();
    let mut cwd = String::new();
    let mut user = None;
    let (status, reply) = match serve(shared, conn, &mut argv, &mut cwd, &mut user) {
        Ok(code) => (code.to_string(), Reply::Exit(code)),
        Err(Refusal(why)) => (format!("refused: {why}"), Reply::Refused(why)),
    };
    // The log first, so a client that has its reply can read the line.
    shared.log(peer_uid, user, &argv, &cwd, &status);
    let _ = (&*conn).write_all(reply.render().as_bytes());
}

fn refuse<T>(why: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal(why.into()))
}

fn serve(
    shared: &Shared,
    conn: &UnixStream,
    argv: &mut Vec<String>,
    cwd: &mut String,
    logged_user: &mut Option<&'static str>,
) -> Result<i32, Refusal> {
    let config = &shared.config;
    let (request, [stdin, stdout, stderr]) = read_request(conn, config.request_timeout)?;
    argv.clone_from(&request.argv);
    cwd.clone_from(&request.cwd);

    let identity = runs_as(&request);
    let ids = config.ids(identity);
    let user = identity.user();
    *logged_user = Some(user);
    let (program, args) = command_line(&request);
    let env = environment(identity, &request.env, &config.env);
    // The command is started by the runner's own binary, which is already
    // the command's user when it enters the folder and replaces itself with
    // the command: root never acts on a path the agent controls.
    let mut command = Command::new(&config.helper);
    command
        .args(["--exec", "--cwd"])
        .arg(&request.cwd)
        .arg("--")
        .arg(program)
        .args(args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        // std sets the groups to none when it sets the uid as root.
        .uid(ids.uid)
        .gid(ids.gid)
        .process_group(0);
    let spawned = command.spawn();
    // The client's streams are not the runner's: close its copies now.
    drop(command);
    let child = match spawned {
        Ok(child) => child,
        Err(e) => return refuse(format!("cannot start the command as {user} ({e})")),
    };
    Ok(supervise(shared, conn, child, ids))
}

/// Waits until `conn` can be read or the deadline passes.
fn wait_readable(conn: &UnixStream, deadline: Instant) -> bool {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        let wait = timespec(left);
        let mut fds = [PollFd::new(conn, PollFlags::IN)];
        match poll(&mut fds, Some(&wait)) {
            Ok(0) => return false,
            Ok(_) => return true,
            Err(Errno::INTR) => {}
            Err(_) => return false,
        }
    }
}

fn timespec(duration: Duration) -> Timespec {
    Timespec {
        tv_sec: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(duration.subsec_nanos()),
    }
}

/// The header with exactly three descriptors, then the body, all within
/// `timeout`.
fn read_request(conn: &UnixStream, timeout: Duration) -> Result<(Request, [OwnedFd; 3]), Refusal> {
    let deadline = Instant::now() + timeout;
    let not_complete = || Refusal(format!("the request was not complete within {timeout:?}"));

    let mut header = [0u8; 4];
    let mut got = 0;
    let mut fds: Vec<OwnedFd> = Vec::new();
    let mut truncated = false;
    let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(8))];
    while got < header.len() {
        if !wait_readable(conn, deadline) {
            return Err(not_complete());
        }
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let received = recvmsg(
            conn,
            &mut [IoSliceMut::new(&mut header[got..])],
            &mut control,
            RecvFlags::CMSG_CLOEXEC,
        );
        let received = match received {
            Ok(received) => received,
            Err(Errno::INTR | Errno::AGAIN) => continue,
            Err(e) => return refuse(format!("cannot read the request ({e})")),
        };
        truncated |= received.flags.contains(ReturnFlags::CTRUNC);
        for message in control.drain() {
            if let RecvAncillaryMessage::ScmRights(received_fds) = message {
                fds.extend(received_fds);
            }
        }
        if received.bytes == 0 {
            return refuse("the client closed the connection before sending a request");
        }
        got += received.bytes;
    }
    let length = decode_length(header)?;
    if truncated {
        return refuse("expected 3 file descriptors, got more than 8");
    }
    let count = fds.len();
    let Ok(fds) = <[OwnedFd; 3]>::try_from(fds) else {
        return refuse(format!("expected 3 file descriptors, got {count}"));
    };

    let mut body = vec![0u8; length as usize];
    let mut filled = 0;
    while filled < body.len() {
        if !wait_readable(conn, deadline) {
            return Err(not_complete());
        }
        match (&*conn).read(&mut body[filled..]) {
            Ok(0) => return refuse("the request was cut short: the client closed the connection"),
            Ok(n) => filled += n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                ) => {}
            Err(e) => return refuse(format!("cannot read the request ({e})")),
        }
    }
    Ok((parse_request(&body)?, fds))
}

/// Waits for the child to end, without reaping it, so its process group id
/// cannot be reused while the runner still means to signal the group.
fn wait_for_exit(pid: Pid) {
    loop {
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        ) {
            Err(Errno::INTR) => {}
            _ => return,
        }
    }
}

/// Passes signals on, handles the client leaving, and returns the exit
/// status: the code, or 128 plus the signal number.
fn supervise(shared: &Shared, conn: &UnixStream, mut child: Child, ids: Ids) -> i32 {
    let config = &shared.config;
    let pgid = child.id();
    let signal = |sig: Sig| {
        // A group that is already gone is not an error worth stopping for.
        let _ = config.signaller.signal_group(ids, pgid, sig);
    };

    let (woken, wake) = match UnixStream::pair() {
        Ok(pair) => pair,
        Err(_) => return finish(&mut child),
    };
    let pid = Pid::from_child(&child);
    thread::spawn(move || {
        wait_for_exit(pid);
        drop(wake);
    });

    let mut client_open = true;
    let mut deadline: Option<Instant> = None;
    let mut pending: Vec<u8> = Vec::new();
    loop {
        let timeout = deadline.map(|d| timespec(d.saturating_duration_since(Instant::now())));
        let (exited, from_client) = {
            let mut fds = vec![PollFd::new(&woken, PollFlags::IN)];
            if client_open {
                fds.push(PollFd::new(conn, PollFlags::IN));
            }
            match poll(&mut fds, timeout.as_ref()) {
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(_) => break,
            }
            (
                !fds[0].revents().is_empty(),
                fds.get(1).is_some_and(|f| !f.revents().is_empty()),
            )
        };
        if exited {
            break;
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            signal(Sig::Kill);
            deadline = None;
        }
        if from_client {
            let mut buf = [0u8; 256];
            let n = match (&*conn).read(&mut buf) {
                Ok(n) => n,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue;
                }
                Err(_) => 0,
            };
            if n == 0 {
                client_open = false;
                signal(Sig::Term);
                deadline = Some(Instant::now() + config.kill_grace);
                continue;
            }
            pending.extend_from_slice(&buf[..n]);
            while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                if let Some(control) = parse_control(&String::from_utf8_lossy(&line)) {
                    signal(control.into());
                }
            }
            if pending.len() > MAX_CONTROL_LINE {
                pending.clear();
            }
        }
    }
    // The command has ended, and is not yet reaped. If the client left,
    // whatever is left in its group is an abandoned command's.
    if deadline.is_some() || !client_open {
        signal(Sig::Kill);
    }
    finish(&mut child)
}

fn finish(child: &mut Child) -> i32 {
    match child.wait() {
        Ok(status) => status
            .code()
            .or_else(|| status.signal().map(|s| 128 + s))
            .unwrap_or(1),
        Err(_) => 1,
    }
}

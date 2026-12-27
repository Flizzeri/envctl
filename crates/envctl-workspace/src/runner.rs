//! The runner: a root daemon that runs the commands Claude Code spawns as
//! `agent`. This module holds what is pure or portable: the configuration,
//! the `/etc/group` parser, the start-up checks, the log line and the
//! helper modes. The server itself is Linux-only.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::protocol::Identity;

#[cfg(target_os = "linux")]
mod serve;
#[cfg(target_os = "linux")]
pub use serve::Runner;

/// The folder of the socket and the log.
pub const RUN_DIR: &str = "/run/envctl";
/// The runner's socket.
pub const SOCKET: &str = "/run/envctl/runner.sock";
/// The runner's log.
pub const LOG: &str = "/run/envctl/runner.log";
/// The group that may open the socket.
pub const GROUP: &str = "envctl-run";
/// How much of a command the log keeps.
pub const LOG_ARGV_MAX: usize = 500;

/// A user and group a command runs as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ids {
    pub uid: u32,
    pub gid: u32,
}

/// Why the runner refused to start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct StartError(pub String);

/// Why `/etc/group` could not give the gid of a group.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GroupError {
    #[error("there is no group `{0}` in /etc/group")]
    Missing(String),
    #[error("/etc/group line {line} is malformed ({why})")]
    Malformed { line: usize, why: String },
    #[error("the group `{0}` is defined more than once in /etc/group")]
    Duplicate(String),
}

/// The gid of the group `name` in the text of `/etc/group`. Strict: every
/// line must be `name:password:gid:members`, whatever group it is about,
/// and the name must occur once. Empty lines are skipped.
pub fn parse_group(text: &str, name: &str) -> Result<u32, GroupError> {
    let mut found = None;
    for (index, line) in text.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        let malformed = |why: &str| GroupError::Malformed {
            line: index + 1,
            why: why.to_string(),
        };
        let fields: Vec<&str> = line.split(':').collect();
        let [group, _password, gid, _members] = fields.as_slice() else {
            return Err(malformed("it does not have four fields"));
        };
        if group.is_empty() {
            return Err(malformed("the group name is empty"));
        }
        let Ok(gid) = gid.parse::<u32>() else {
            return Err(malformed("the gid is not a number"));
        };
        if *group == name {
            if found.is_some() {
                return Err(GroupError::Duplicate(name.to_string()));
            }
            found = Some(gid);
        }
    }
    found.ok_or_else(|| GroupError::Missing(name.to_string()))
}

/// What the start-up check needs to know about `/run/envctl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirInfo {
    pub is_dir: bool,
    pub is_symlink: bool,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

impl DirInfo {
    /// From the metadata of the path itself, not of what a link points at.
    pub fn from_metadata(meta: &std::fs::Metadata) -> DirInfo {
        use std::os::unix::fs::MetadataExt;
        DirInfo {
            is_dir: meta.is_dir(),
            is_symlink: meta.file_type().is_symlink(),
            uid: meta.uid(),
            gid: meta.gid(),
            mode: meta.mode(),
        }
    }
}

/// The run folder must be a real folder owned by `owner_uid:gid`, mode 0750.
pub fn check_run_dir(
    path: &Path,
    info: &DirInfo,
    owner_uid: u32,
    gid: u32,
) -> Result<(), StartError> {
    let shown = path.display();
    let refuse = |why: String| {
        Err(StartError(format!(
            "{shown} {why}; refused to start, because the socket and the log live there"
        )))
    };
    if info.is_symlink {
        return refuse("is a symbolic link".to_string());
    }
    if !info.is_dir {
        return refuse("is not a folder".to_string());
    }
    if info.uid != owner_uid {
        return refuse(format!(
            "has the wrong owner (uid {}, wanted {owner_uid})",
            info.uid
        ));
    }
    if info.gid != gid {
        return refuse(format!(
            "has the wrong group (gid {}, wanted {gid})",
            info.gid
        ));
    }
    if info.mode & 0o7777 != 0o750 {
        return refuse(format!(
            "has the wrong mode ({:04o}, wanted 0750)",
            info.mode & 0o7777
        ));
    }
    Ok(())
}

/// A UTC time as `2001-09-09T01:46:40Z`.
pub fn utc_timestamp(secs: u64) -> String {
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let days = i64::try_from(secs / 86_400).unwrap_or(i64::MAX / 2);
    let rest = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// `text` cut to at most `max` bytes, on a character boundary.
pub fn cut_at(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// One line of the log, newline included.
///
/// `user` is the user the command ran as, or `None` for a request refused
/// before one was chosen, which is logged as `-`.
pub fn log_line(
    time: &str,
    peer_uid: u32,
    user: Option<&str>,
    argv: &[String],
    cwd: &str,
    status: &str,
) -> String {
    // JSON keeps the line whole: it escapes newlines. The status is free
    // text, so its line breaks become spaces.
    let argv = serde_json::to_string(argv).unwrap_or_default();
    let cwd = serde_json::to_string(cwd).unwrap_or_default();
    let status = status.replace(['\n', '\r'], " ");
    format!(
        "{time} peer uid {peer_uid} as={} argv={} cwd={cwd} status={status}\n",
        user.unwrap_or("-"),
        cut_at(&argv, LOG_ARGV_MAX)
    )
}

/// A signal the runner sends to a command's process group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sig {
    Hup,
    Int,
    Term,
    Kill,
}

impl Sig {
    /// The Linux signal number.
    pub fn number(self) -> i32 {
        match self {
            Sig::Hup => 1,
            Sig::Int => 2,
            Sig::Kill => 9,
            Sig::Term => 15,
        }
    }

    /// Only these four exist for the runner; any other number is refused.
    pub fn from_number(n: i32) -> Option<Sig> {
        match n {
            1 => Some(Sig::Hup),
            2 => Some(Sig::Int),
            9 => Some(Sig::Kill),
            15 => Some(Sig::Term),
            _ => None,
        }
    }
}

impl From<crate::protocol::Signal> for Sig {
    fn from(signal: crate::protocol::Signal) -> Sig {
        use crate::protocol::Signal;
        match signal {
            Signal::Hup => Sig::Hup,
            Signal::Int => Sig::Int,
            Signal::Term => Sig::Term,
        }
    }
}

/// What the runner binary was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// No arguments: the daemon.
    Serve,
    /// `--signal <n> --pgid <n>`: signal a process group, then exit. The
    /// runner starts itself this way as the command's user, because root in
    /// the workspace has no `CAP_KILL`.
    Signal { sig: Sig, pgid: u32 },
    /// `--exec --cwd <dir> -- <program> <args...>`: as the command's user,
    /// enter the folder and replace itself with the command.
    Exec {
        cwd: String,
        program: String,
        args: Vec<String>,
    },
    /// `--probe`: connect to the runner's socket, send nothing, close, and
    /// exit 0 (a runner listens), 1 (none does) or 2 (cannot tell).
    Probe,
}

/// The mode for the arguments after the program name. Strict.
pub fn parse_mode(args: &[String]) -> Result<Mode, String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] => Ok(Mode::Serve),
        ["--signal", sig, "--pgid", pgid] => {
            let sig = sig
                .parse::<i32>()
                .ok()
                .and_then(Sig::from_number)
                .ok_or_else(|| format!("--signal: {sig:?} is not one of 1, 2, 9, 15"))?;
            let pgid = pgid
                .parse::<u32>()
                .ok()
                .filter(|n| *n > 1)
                .ok_or_else(|| format!("--pgid: {pgid:?} is not a process group id above 1"))?;
            Ok(Mode::Signal { sig, pgid })
        }
        ["--probe"] => Ok(Mode::Probe),
        ["--exec", "--cwd", cwd, "--", program, rest @ ..] => {
            if !cwd.starts_with('/') {
                return Err(format!("--cwd: {cwd:?} is not an absolute path"));
            }
            if program.is_empty() {
                return Err("--exec: the program is empty".to_string());
            }
            Ok(Mode::Exec {
                cwd: (*cwd).to_string(),
                program: (*program).to_string(),
                args: rest.iter().map(|a| (*a).to_string()).collect(),
            })
        }
        other => Err(format!(
            "unknown arguments {other:?}; use no arguments, `--signal <n> --pgid <n>`, `--exec --cwd <dir> -- <program> <args...>` or `--probe`"
        )),
    }
}

fn kill_group(pgid: u32, sig: Sig) -> Result<(), String> {
    use rustix::process::{Pid, Signal, kill_process_group};
    let pid = i32::try_from(pgid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| format!("{pgid} is not a process group id"))?;
    let signal = match sig {
        Sig::Hup => Signal::HUP,
        Sig::Int => Signal::INT,
        Sig::Term => Signal::TERM,
        Sig::Kill => Signal::KILL,
    };
    match kill_process_group(pid, signal) {
        // The group is already gone: nothing to do.
        Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Points the runner's own stdin and stdout at /dev/null.
pub fn detach_stdio() -> std::io::Result<()> {
    let null = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")?;
    rustix::stdio::dup2_stdin(&null)?;
    rustix::stdio::dup2_stdout(&null)?;
    Ok(())
}

/// The name of the user this process runs as, for messages.
fn current_user() -> String {
    let uid = rustix::process::getuid().as_raw();
    if uid == Identity::Agent.uid() {
        Identity::Agent.user().to_string()
    } else if uid == Identity::Hook.uid() {
        Identity::Hook.user().to_string()
    } else {
        format!("uid {uid}")
    }
}

/// `--exec`: runs already as the command's user, enters the folder as that
/// user, and replaces itself with the command, in the environment it was
/// given and no other. Returns only on failure, with the exit code. It never
/// runs as root, so a bug cannot run the agent's command as root, and root
/// never enters a path the agent controls.
fn exec_as_user(cwd: &str, program: &str, args: &[String]) -> i32 {
    use std::os::unix::process::CommandExt;

    if rustix::process::getuid().is_root() || rustix::process::geteuid().is_root() {
        eprintln!(
            "envctl-run: refused: --exec will not run as root (the command must run as its own user)"
        );
        return 126;
    }
    let user = current_user();
    if let Err(e) = std::env::set_current_dir(cwd) {
        eprintln!("envctl-run: refused: cannot enter {cwd} as {user} ({e})");
        return 126;
    }
    let error = std::process::Command::new(program)
        .args(args)
        .env_clear()
        .envs(std::env::vars_os())
        .exec();
    eprintln!("envctl-run: refused: cannot start the command as {user} ({error})");
    126
}

/// Runs a helper mode and returns the exit code. Errors go to standard error.
pub fn run_helper(mode: &Mode) -> i32 {
    match mode {
        Mode::Signal { sig, pgid } => match kill_group(*pgid, *sig) {
            Ok(()) => 0,
            Err(why) => {
                eprintln!("envctl-runner: cannot signal group {pgid} ({why})");
                1
            }
        },
        Mode::Exec { cwd, program, args } => exec_as_user(cwd, program, args),
        Mode::Probe => match probe_socket(Path::new(SOCKET)) {
            Probe::Failed(why) => {
                eprintln!(
                    "envctl-runner: refused: cannot tell whether a runner is listening ({why})"
                );
                2
            }
            outcome => outcome.exit_code(),
        },
        Mode::Serve => 2,
    }
}

/// What connecting to the runner's socket showed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// A listener accepted the connection.
    Listening,
    /// There is no socket, or nobody listens on it.
    NotListening,
    /// Anything else, with the reason.
    Failed(String),
}

impl Probe {
    /// The exit code of `--probe`.
    pub fn exit_code(&self) -> i32 {
        match self {
            Probe::Listening => 0,
            Probe::NotListening => 1,
            Probe::Failed(_) => 2,
        }
    }
}

/// Connects to the socket at `path`, sends nothing and closes.
pub fn probe_socket(path: &Path) -> Probe {
    use std::io::ErrorKind;
    use std::os::unix::fs::FileTypeExt;
    // Linux refuses a connection to a regular file like one to a dead
    // socket, so look at what is there first.
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_socket() => {
            return Probe::Failed(format!("{} is not a socket", path.display()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Probe::NotListening,
        Err(e) => return Probe::Failed(format!("cannot look at {} ({e})", path.display())),
    }
    match std::os::unix::net::UnixStream::connect(path) {
        Ok(_) => Probe::Listening,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            Probe::NotListening
        }
        Err(e) => Probe::Failed(format!("cannot connect to {} ({e})", path.display())),
    }
}

/// Sends a signal to a process group as the user that owns it.
pub trait Signaller: Send + Sync {
    fn signal_group(&self, as_user: Ids, pgid: u32, sig: Sig) -> Result<(), String>;
}

/// Signals from the runner's own process. Fine for tests, and for a runner
/// that has the capability. Ignores the user.
pub struct DirectSignaller;

impl Signaller for DirectSignaller {
    fn signal_group(&self, as_user: Ids, pgid: u32, sig: Sig) -> Result<(), String> {
        let _ = as_user;
        kill_group(pgid, sig)
    }
}

/// Signals by running the runner's own binary as the user, in `--signal`
/// mode.
pub struct HelperSignaller {
    pub exe: PathBuf,
}

impl Signaller for HelperSignaller {
    fn signal_group(&self, as_user: Ids, pgid: u32, sig: Sig) -> Result<(), String> {
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;
        let status = std::process::Command::new(&self.exe)
            .args([
                "--signal",
                &sig.number().to_string(),
                "--pgid",
                &pgid.to_string(),
            ])
            .env_clear()
            .uid(as_user.uid)
            .gid(as_user.gid)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| {
                format!(
                    "cannot run {} as uid {} ({e})",
                    self.exe.display(),
                    as_user.uid
                )
            })?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("the signal helper failed ({status})"))
        }
    }
}

/// Everything the runner is driven by. `Config::production` has the real
/// values; tests use their own.
#[derive(Clone)]
pub struct Config {
    pub run_dir: PathBuf,
    pub socket: PathBuf,
    pub log: PathBuf,
    /// The gid of `envctl-run`.
    pub run_gid: u32,
    /// The owner the run folder must have: root.
    pub run_dir_owner: u32,
    /// The one uid that may use the socket.
    pub peer_uid: u32,
    pub agent: Ids,
    pub hook: Ids,
    pub max_connections: usize,
    pub request_timeout: Duration,
    pub kill_grace: Duration,
    /// The runner's own environment, for the proxy variables.
    pub env: BTreeMap<String, String>,
    /// The runner's binary, run as the command's user, in `--exec` mode, for every command.
    pub helper: PathBuf,
    pub signaller: Arc<dyn Signaller>,
}

impl Config {
    /// The values the workspace uses.
    pub fn production(run_gid: u32, env: BTreeMap<String, String>, exe: PathBuf) -> Config {
        let ids = |identity: Identity| Ids {
            uid: identity.uid(),
            gid: identity.gid(),
        };
        Config {
            run_dir: PathBuf::from(RUN_DIR),
            socket: PathBuf::from(SOCKET),
            log: PathBuf::from(LOG),
            run_gid,
            run_dir_owner: 0,
            peer_uid: 1001,
            agent: ids(Identity::Agent),
            hook: ids(Identity::Hook),
            max_connections: 64,
            request_timeout: Duration::from_secs(10),
            kill_grace: Duration::from_secs(2),
            env,
            signaller: Arc::new(HelperSignaller { exe: exe.clone() }),
            helper: exe,
        }
    }

    /// The user and group a command with this identity runs as.
    pub fn ids(&self, identity: Identity) -> Ids {
        match identity {
            Identity::Agent => self.agent,
            Identity::Hook => self.hook,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GROUP_FILE: &str = "root:x:0:\nagent:x:1000:\nclaude:x:1001:\nenvctl-run:x:1002:claude\n";

    #[test]
    fn group_found() {
        assert_eq!(parse_group(GROUP_FILE, "envctl-run"), Ok(1002));
        assert_eq!(parse_group(GROUP_FILE, "root"), Ok(0));
    }

    #[test]
    fn group_missing() {
        assert_eq!(
            parse_group(GROUP_FILE, "nobody"),
            Err(GroupError::Missing("nobody".into()))
        );
        assert_eq!(
            parse_group("", "envctl-run"),
            Err(GroupError::Missing("envctl-run".into()))
        );
    }

    #[test]
    fn a_malformed_line_refuses_even_one_about_another_group() {
        for bad in [
            "envctl-run:x:abc:\n",
            "envctl-run:x:1002\n",
            "envctl-run:x:1002:a:b\n",
            ":x:1002:\n",
            "envctl-run:x:-1:\n",
            "envctl-run:x:99999999999:\n",
        ] {
            let err = parse_group(bad, "envctl-run").unwrap_err();
            assert!(
                matches!(err, GroupError::Malformed { line: 1, .. }),
                "{bad:?}: {err:?}"
            );
        }
        let text = "envctl-run:x:1002:\nbroken line\n";
        let err = parse_group(text, "envctl-run").unwrap_err();
        assert!(
            matches!(err, GroupError::Malformed { line: 2, .. }),
            "{err:?}"
        );
    }

    #[test]
    fn a_duplicate_name_refuses_even_with_the_same_gid() {
        for text in [
            "envctl-run:x:1002:\nenvctl-run:x:1003:\n",
            "envctl-run:x:1002:\nenvctl-run:x:1002:\n",
        ] {
            assert_eq!(
                parse_group(text, "envctl-run"),
                Err(GroupError::Duplicate("envctl-run".into()))
            );
        }
    }

    #[test]
    fn empty_lines_are_skipped() {
        assert_eq!(parse_group("\nenvctl-run:x:7:\n\n", "envctl-run"), Ok(7));
    }

    fn good_dir() -> DirInfo {
        DirInfo {
            is_dir: true,
            is_symlink: false,
            uid: 0,
            gid: 1002,
            mode: 0o040750,
        }
    }

    #[test]
    fn the_run_dir_must_be_exactly_right() {
        let path = Path::new("/run/envctl");
        assert_eq!(check_run_dir(path, &good_dir(), 0, 1002), Ok(()));
        let wrong: [(&str, DirInfo); 6] = [
            (
                "mode",
                DirInfo {
                    mode: 0o040755,
                    ..good_dir()
                },
            ),
            (
                "mode",
                DirInfo {
                    mode: 0o041750,
                    ..good_dir()
                },
            ),
            (
                "owner",
                DirInfo {
                    uid: 1001,
                    ..good_dir()
                },
            ),
            (
                "group",
                DirInfo {
                    gid: 1001,
                    ..good_dir()
                },
            ),
            (
                "symbolic link",
                DirInfo {
                    is_symlink: true,
                    is_dir: false,
                    mode: 0o120777,
                    ..good_dir()
                },
            ),
            (
                "not a folder",
                DirInfo {
                    is_dir: false,
                    mode: 0o100750,
                    ..good_dir()
                },
            ),
        ];
        for (what, info) in wrong {
            let err = check_run_dir(path, &info, 0, 1002).unwrap_err();
            assert!(err.0.contains("/run/envctl"), "{what}: {err}");
            assert!(
                err.0.contains(what) || what == "not a folder",
                "{what}: {err}"
            );
        }
    }

    #[test]
    fn a_symlink_is_refused_even_if_it_looks_right() {
        let info = DirInfo {
            is_symlink: true,
            ..good_dir()
        };
        assert!(check_run_dir(Path::new("/run/envctl"), &info, 0, 1002).is_err());
    }

    #[test]
    fn dir_info_reads_a_real_symlink_as_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let info = DirInfo::from_metadata(&std::fs::symlink_metadata(&link).unwrap());
        assert!(info.is_symlink);
        assert!(!info.is_dir);
        let info = DirInfo::from_metadata(&std::fs::symlink_metadata(&real).unwrap());
        assert!(info.is_dir && !info.is_symlink);
    }

    #[test]
    fn timestamps_are_utc() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(1_000_000_000), "2001-09-09T01:46:40Z");
        assert_eq!(utc_timestamp(1_709_164_800), "2024-02-29T00:00:00Z");
        assert_eq!(utc_timestamp(1_798_761_599), "2026-12-31T23:59:59Z");
    }

    #[test]
    fn cut_at_keeps_character_boundaries() {
        assert_eq!(cut_at("abc", 5), "abc");
        assert_eq!(cut_at("abcdef", 3), "abc");
        assert_eq!(cut_at("aéb", 2), "a");
        assert_eq!(cut_at("aéb", 3), "aé");
    }

    #[test]
    fn a_log_line_has_the_spec_fields_on_one_line() {
        let line = log_line(
            "2001-09-09T01:46:40Z",
            1001,
            Some("agent"),
            &["ls".into(), "-l".into()],
            "/work",
            "0",
        );
        assert_eq!(
            line,
            "2001-09-09T01:46:40Z peer uid 1001 as=agent argv=[\"ls\",\"-l\"] cwd=\"/work\" status=0\n"
        );
    }

    #[test]
    fn a_request_refused_before_a_user_was_chosen_is_logged_as_dash() {
        let line = log_line("t", 1001, None, &[], "", "refused: bad");
        assert!(line.contains(" peer uid 1001 as=- argv="), "{line}");
    }

    #[test]
    fn a_long_argv_is_cut_at_500_bytes() {
        let line = log_line("t", 1, None, &["x".repeat(600)], "/w", "0");
        let argv = line
            .split(" argv=")
            .nth(1)
            .unwrap()
            .split(" cwd=")
            .next()
            .unwrap();
        assert_eq!(argv.len(), LOG_ARGV_MAX);
        let wide = log_line("t", 1, None, &["é".repeat(400)], "/w", "0");
        let argv = wide
            .split(" argv=")
            .nth(1)
            .unwrap()
            .split(" cwd=")
            .next()
            .unwrap();
        assert!((499..=500).contains(&argv.len()), "{}", argv.len());
    }

    #[test]
    fn newlines_cannot_split_a_log_line() {
        let line = log_line(
            "t",
            1,
            None,
            &["a\nb".into()],
            "/w\n/x",
            "refused: bad\nthing\r",
        );
        assert_eq!(line.matches('\n').count(), 1, "{line:?}");
        assert!(!line.contains('\r'), "{line:?}");
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn no_arguments_serve() {
        assert_eq!(parse_mode(&[]), Ok(Mode::Serve));
    }

    #[test]
    fn the_helper_modes_parse() {
        assert_eq!(
            parse_mode(&args(&["--signal", "15", "--pgid", "1234"])),
            Ok(Mode::Signal {
                sig: Sig::Term,
                pgid: 1234
            })
        );
        assert_eq!(
            parse_mode(&args(&["--signal", "9", "--pgid", "77"])),
            Ok(Mode::Signal {
                sig: Sig::Kill,
                pgid: 77
            })
        );
        assert_eq!(
            parse_mode(&args(&[
                "--exec", "--cwd", "/work", "--", "ls", "-l", "--", "x"
            ])),
            Ok(Mode::Exec {
                cwd: "/work".to_string(),
                program: "ls".to_string(),
                args: args(&["-l", "--", "x"]),
            })
        );
        assert_eq!(
            parse_mode(&args(&[
                "--exec",
                "--cwd",
                "/",
                "--",
                "/bin/bash",
                "-c",
                "x"
            ])),
            Ok(Mode::Exec {
                cwd: "/".to_string(),
                program: "/bin/bash".to_string(),
                args: args(&["-c", "x"]),
            })
        );
    }

    #[test]
    fn the_helper_modes_refuse_anything_else() {
        for bad in [
            &["--signal", "3", "--pgid", "1234"][..],
            &["--signal", "15", "--pgid", "0"],
            &["--signal", "15", "--pgid", "1"],
            &["--signal", "15", "--pgid", "-1"],
            &["--signal", "x", "--pgid", "5"],
            &["--signal", "15"],
            &["--pgid", "5", "--signal", "15"],
            &["--signal", "15", "--pgid", "5", "extra"],
            &["--enter"],
            &["--enter", "/work"],
            &["--exec"],
            &["--exec", "--cwd", "/work"],
            &["--exec", "--cwd", "/work", "--"],
            &["--exec", "--cwd", "relative", "--", "ls"],
            &["--exec", "--cwd", "/work", "ls"],
            &["--exec", "--", "ls"],
            &["--cwd", "/work", "--exec", "--", "ls"],
            &["--exec", "--cwd", "/work", "--", ""],
            &["--probe", "extra"],
            &["--probe", "--probe"],
            &["--bogus"],
            &["serve"],
        ] {
            assert!(parse_mode(&args(bad)).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn probe_mode_parses() {
        assert_eq!(parse_mode(&args(&["--probe"])), Ok(Mode::Probe));
    }

    #[test]
    fn a_missing_path_is_not_listening() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = probe_socket(&dir.path().join("none.sock"));
        assert_eq!(outcome, Probe::NotListening);
        assert_eq!(outcome.exit_code(), 1);
    }

    #[test]
    fn a_stale_socket_file_is_not_listening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stale.sock");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        assert_eq!(probe_socket(&path), Probe::NotListening);
    }

    #[test]
    fn a_listener_is_listening_and_the_probe_sends_nothing() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let outcome = probe_socket(&path);
        assert_eq!(outcome, Probe::Listening);
        assert_eq!(outcome.exit_code(), 0);
        let (mut conn, _) = listener.accept().unwrap();
        let mut rest = Vec::new();
        conn.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty());
    }

    #[test]
    fn a_regular_file_is_a_failure_with_a_reason() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain");
        std::fs::write(&path, "x").unwrap();
        let outcome = probe_socket(&path);
        assert!(matches!(outcome, Probe::Failed(_)), "{outcome:?}");
        assert_eq!(outcome.exit_code(), 2);
    }

    #[test]
    fn only_four_signals_exist() {
        for sig in [Sig::Hup, Sig::Int, Sig::Term, Sig::Kill] {
            assert_eq!(Sig::from_number(sig.number()), Some(sig));
        }
        for n in [0, 3, 10, 17, -9, 64] {
            assert_eq!(Sig::from_number(n), None, "{n}");
        }
    }

    #[test]
    fn production_values_agree_with_the_protocol() {
        let config = Config::production(
            1002,
            BTreeMap::new(),
            PathBuf::from("/usr/local/sbin/envctl-runner"),
        );
        assert!(crate::protocol::may_connect(config.peer_uid));
        assert_eq!(
            config.agent,
            Ids {
                uid: Identity::Agent.uid(),
                gid: Identity::Agent.gid()
            }
        );
        assert_eq!(
            config.hook,
            Ids {
                uid: Identity::Hook.uid(),
                gid: Identity::Hook.gid()
            }
        );
        assert_eq!(config.run_gid, 1002);
        assert_eq!(config.run_dir_owner, 0);
        assert_eq!(config.socket, Path::new(SOCKET));
        assert_eq!(config.log, Path::new(LOG));
        assert_eq!(config.run_dir, Path::new(RUN_DIR));
        assert_eq!(config.max_connections, 64);
        assert_eq!(config.request_timeout, Duration::from_secs(10));
        assert_eq!(config.kill_grace, Duration::from_secs(2));
        assert_eq!(config.ids(Identity::Agent), config.agent);
        assert_eq!(config.ids(Identity::Hook), config.hook);
    }

    #[test]
    fn the_direct_signaller_signals_a_whole_process_group() {
        use std::os::unix::process::{CommandExt, ExitStatusExt};
        let mut child = std::process::Command::new("sleep")
            .arg("100")
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = child.id();
        let me = Ids { uid: 0, gid: 0 };
        DirectSignaller.signal_group(me, pgid, Sig::Term).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.and_then(|s| s.signal()), Some(15));
    }
}

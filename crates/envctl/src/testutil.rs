//! Helpers shared by the tests: a fake engine runner and a home folder in a
//! temp directory.

use crate::cli::Cli;
use crate::desired::*;
use crate::dirs::EnvVars;
use crate::engine::{Output, RunError, Runner};
use crate::inject::{Clock, LineSource};
use crate::run::{Context, run};
use clap::Parser;
use envctl_config::{Platform, StdFs};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A runner that answers the connection query with a canned result.
pub struct FakeRunner(pub Option<&'static str>);

impl Runner for FakeRunner {
    fn run(&self, _p: &str, _a: &[&str], _l: Duration) -> Result<Output, RunError> {
        match self.0 {
            Some(json) => Ok(Output {
                stdout: json.as_bytes().to_vec(),
                stderr: vec![],
                success: true,
            }),
            None => Err(RunError::TimedOut),
        }
    }
}

/// Something that happens on the host when a command is asked.
type Hook = (Vec<String>, Box<dyn Fn()>);

/// What a [`Script`] answers to a command line.
#[derive(Debug, Clone)]
pub enum Reply {
    /// Success, with this on stdout.
    Says(String),
    /// A non-zero exit, with this on stderr.
    Fails(String),
    /// It did not finish in time.
    TimedOut,
    /// These answers in turn, the last one for every ask after them.
    Seq(std::rc::Rc<std::cell::RefCell<std::collections::VecDeque<Reply>>>),
}

impl Reply {
    pub fn seq(replies: Vec<Reply>) -> Self {
        Self::Seq(std::rc::Rc::new(std::cell::RefCell::new(replies.into())))
    }

    /// The answer for this ask, stepping a sequence.
    fn next(&self) -> Reply {
        match self {
            Self::Seq(q) => {
                let mut q = q.borrow_mut();
                let first = if q.len() > 1 {
                    q.pop_front()
                } else {
                    q.front().cloned()
                };
                first.map_or(Reply::TimedOut, |r| r.next())
            }
            other => other.clone(),
        }
    }
}

/// A fake runner that answers by the start of the arguments, and records
/// every command it was asked to run. A command nobody scripted times out,
/// as if there were no engine.
#[derive(Default)]
pub struct Script {
    replies: Vec<(Vec<String>, Reply)>,
    hooks: Vec<Hook>,
    pub calls: std::cell::RefCell<Vec<(String, Vec<String>, Duration)>>,
}

impl Script {
    pub fn new() -> Self {
        Self::default()
    }

    /// Answer commands whose arguments start with `prefix`.
    pub fn on<S: AsRef<str>>(mut self, prefix: &[S], reply: Reply) -> Self {
        let prefix = prefix.iter().map(|a| a.as_ref().to_owned()).collect();
        self.replies.push((prefix, reply));
        self
    }

    /// Run `hook` whenever a command whose arguments start with `prefix` is
    /// asked, before it is answered: something that changes on the host in
    /// the middle of a run.
    pub fn hook<S: AsRef<str>>(mut self, prefix: &[S], hook: impl Fn() + 'static) -> Self {
        let prefix = prefix.iter().map(|a| a.as_ref().to_owned()).collect();
        self.hooks.push((prefix, Box::new(hook)));
        self
    }

    /// A rootless Podman 5 that answers `podman info`.
    pub fn podman_ok() -> Self {
        Self::new().on(INFO, Reply::Says(info_json(true, "5.8.11")))
    }

    /// Every command asked, as one line each: the program, then the
    /// arguments, an empty one as `''`.
    pub fn lines(&self) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .map(|(program, args, _)| {
                let args: Vec<&str> = args
                    .iter()
                    .map(|a| if a.is_empty() { "''" } else { a.as_str() })
                    .collect();
                format!("{program} {}", args.join(" "))
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    pub fn commands(&self) -> Vec<Vec<String>> {
        self.calls.borrow().iter().map(|c| c.1.clone()).collect()
    }
}

impl Runner for Script {
    fn run(&self, program: &str, args: &[&str], limit: Duration) -> Result<Output, RunError> {
        self.calls.borrow_mut().push((
            program.to_owned(),
            args.iter().map(|a| (*a).to_owned()).collect(),
            limit,
        ));
        let starts = |prefix: &Vec<String>| {
            prefix.len() <= args.len() && prefix.iter().zip(args).all(|(p, a)| p == a)
        };
        for (_, hook) in self.hooks.iter().filter(|(prefix, _)| starts(prefix)) {
            hook();
        }
        let found = self.replies.iter().find(|(prefix, _)| starts(prefix));
        match found.map(|(_, r)| r.next()).as_ref() {
            Some(Reply::Says(out)) => Ok(Output {
                stdout: out.clone().into_bytes(),
                stderr: vec![],
                success: true,
            }),
            Some(Reply::Fails(err)) => Ok(Output {
                stdout: vec![],
                stderr: err.clone().into_bytes(),
                success: false,
            }),
            Some(Reply::TimedOut | Reply::Seq(_)) | None => Err(RunError::TimedOut),
        }
    }
}

/// A runner that does what `ssh-keygen` does to the disk, as a program
/// that is not run: it writes the key pair, the private key with a mode
/// that is not 0600. Every command, `ssh-keygen` too, goes to the script.
pub struct WithKeygen<'a>(pub &'a Script);

impl Runner for WithKeygen<'_> {
    fn run(&self, program: &str, args: &[&str], limit: Duration) -> Result<Output, RunError> {
        let out = self.0.run(program, args, limit)?;
        if program == "ssh-keygen" && out.success {
            let after = |flag: &str| {
                args.iter()
                    .position(|a| *a == flag)
                    .and_then(|i| args.get(i + 1))
                    .copied()
                    .unwrap_or("")
            };
            let (file, comment) = (after("-f"), after("-C"));
            let tag: String = comment
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .collect();
            std::fs::write(file, format!("FAKE PRIVATE KEY {comment}\n")).unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644)).unwrap();
            std::fs::write(
                format!("{file}.pub"),
                format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{tag} {comment}\n"),
            )
            .unwrap();
        }
        Ok(out)
    }
}

/// The arguments of the preflight.
pub const INFO: &[&str] = &["info", "--format", "json"];

/// `podman info --format json`, trimmed to what is read plus a few fields
/// around it, as real Podman 5.8 prints it.
pub fn info_json(rootless: bool, version: &str) -> String {
    format!(
        r#"{{
  "host": {{
    "arch": "amd64",
    "security": {{
      "apparmorEnabled": false,
      "rootless": {rootless},
      "seccompEnabled": true,
      "selinuxEnabled": true
    }}
  }},
  "version": {{
    "APIVersion": "{version}",
    "Version": "{version}",
    "Os": "linux"
  }}
}}"#
    )
}

/// A home folder in a temp directory, with envctl's configuration folder
/// (mode 0700) holding `environments/<name>.toml`, and a `code` folder.
pub struct Machine {
    pub _t: tempfile::TempDir,
    pub home: PathBuf,
}

pub fn private(p: &Path) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).unwrap();
}

pub fn machine(file: &str, text: &str) -> Machine {
    let t = tempfile::tempdir().unwrap();
    let home = t.path().canonicalize().unwrap().join("home");
    let envs = home.join(".config/envctl/environments");
    std::fs::create_dir_all(&envs).unwrap();
    std::fs::create_dir_all(home.join("code/secrets")).unwrap();
    private(&home.join(".config/envctl"));
    // `rw` folders get group write from `apply`; tests that are not about
    // that start with a folder that has it, whatever the umask.
    std::fs::set_permissions(home.join("code"), std::fs::Permissions::from_mode(0o775)).unwrap();
    std::fs::write(envs.join(file), text).unwrap();
    Machine { _t: t, home }
}

pub struct Ran {
    pub code: u8,
    pub out: String,
    pub err: String,
}

pub fn go(m: &Machine, runner: &dyn Runner, args: &[&str]) -> Ran {
    go_on(Platform::Linux, m, runner, args)
}

/// Like [`go`], as if on another platform.
pub fn go_on(platform: Platform, m: &Machine, runner: &dyn Runner, args: &[&str]) -> Ran {
    Go::new(m, runner).platform(platform).run(args)
}

/// A clock that only moves when something sleeps on it.
#[derive(Default)]
pub struct FakeClock {
    now: std::cell::Cell<Duration>,
    /// Every sleep asked for, in order.
    pub slept: std::cell::RefCell<Vec<Duration>>,
}

impl FakeClock {
    pub fn at(secs: u64) -> Self {
        Self {
            now: std::cell::Cell::new(Duration::from_secs(secs)),
            slept: std::cell::RefCell::default(),
        }
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Duration {
        self.now.get()
    }

    fn sleep(&self, d: Duration) {
        self.slept.borrow_mut().push(d);
        self.now.set(self.now.get() + d);
    }
}

/// Lines a user would type, in order; the end of input after them.
#[derive(Default)]
pub struct Answers(pub std::cell::RefCell<std::collections::VecDeque<String>>);

impl Answers {
    pub fn of(lines: &[&str]) -> Self {
        Self(std::cell::RefCell::new(
            lines.iter().map(|l| (*l).to_owned()).collect(),
        ))
    }
}

impl LineSource for Answers {
    fn read_line(&self) -> std::io::Result<Option<String>> {
        Ok(self.0.borrow_mut().pop_front())
    }
}

/// One command run against a machine, with the knobs tests turn.
pub struct Go<'a> {
    m: &'a Machine,
    runner: &'a dyn Runner,
    platform: Platform,
    podman: Option<PathBuf>,
    terminal: bool,
    answers: Answers,
    pub clock: FakeClock,
}

impl<'a> Go<'a> {
    pub fn new(m: &'a Machine, runner: &'a dyn Runner) -> Self {
        Self {
            m,
            runner,
            platform: Platform::Linux,
            podman: None,
            terminal: false,
            answers: Answers::default(),
            clock: FakeClock::at(1_000_000),
        }
    }

    pub fn platform(mut self, platform: Platform) -> Self {
        self.platform = platform;
        self
    }

    pub fn podman(mut self, path: &str) -> Self {
        self.podman = Some(PathBuf::from(path));
        self
    }

    /// As on a terminal, where the user types these lines.
    pub fn terminal(mut self, lines: &[&str]) -> Self {
        self.terminal = true;
        self.answers = Answers::of(lines);
        self
    }

    pub fn run(&self, args: &[&str]) -> Ran {
        let m = self.m;
        let cli =
            Cli::try_parse_from(std::iter::once("envctl").chain(args.iter().copied())).unwrap();
        let uid = std::fs::metadata(&m.home).unwrap().uid();
        let ctx = Context {
            vars: EnvVars {
                home: Some(m.home.clone()),
                ..EnvVars::default()
            },
            uid,
            platform: self.platform,
            podman: self.podman.clone(),
            runner: self.runner,
            fs: &StdFs,
            is_terminal: self.terminal,
            input: &self.answers,
            clock: &self.clock,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&cli, &ctx, &mut out, &mut err);
        Ran {
            code,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    }
}

pub const NO_ENGINE: FakeRunner = FakeRunner(None);

pub const GOOD: &str = r#"
envctl = 1
name = "proj"
mounts = [
  { host = "~/code", at = "/work", mode = "rw" },
  { at = "/work/secrets", mode = "hidden" },
  { at = "/home/agent/.cache", mode = "volume" },
]
[network]
allow = ["registry.npmjs.org"]
"#;

pub fn sample() -> Desired {
    Desired {
        schema: SCHEMA,
        name: "proj".into(),
        engine: EngineName::Podman,
        proxy: Proxy {
            allow: vec!["registry.npmjs.org".into()],
        },
        workspace: Workspace {
            image: WORKSPACE_IMAGE.into(),
            mounts: vec![
                DMount::Bind {
                    at: "/work".into(),
                    access: AccessName::Rw,
                    host: "~/code".into(),
                    resolved: "/home/a/code".into(),
                    kind: KindName::Directory,
                    sensitive: false,
                    credentials: vec![],
                },
                DMount::Hidden {
                    at: "/work/secrets".into(),
                    host: "/home/a/code/secrets".into(),
                    kind: KindName::Directory,
                },
                DMount::Redacted {
                    at: "/work/.env".into(),
                    host: "/home/a/code/.env".into(),
                    show: vec!["PORT".into()],
                },
                DMount::Volume {
                    at: "/home/agent/.cache".into(),
                },
            ],
        },
        to_create: vec![ToCreate {
            path: "/home/a/code/node_modules".into(),
            kind: KindName::Directory,
        }],
        group_write: vec![],
        ssh: SshEntry {
            alias: "envctl-proj".into(),
            kex: KexName::PqOnly,
        },
        volumes: None,
    }
}

/// The record of what was applied for [`sample`], with this file text.
pub fn sample_applied() -> Applied {
    Applied {
        desired: sample(),
        source: "envctl = 1\nname = \"proj\"\n".into(),
    }
}

/// Root reads a mode-000 file anyway, so tests that rely on a permission
/// denial cannot hold. Prints why and returns true when the test must stop.
pub fn skip_as_root(test: &str) -> bool {
    let root = rustix::process::geteuid().is_root();
    if root {
        eprintln!("skipping the unreadable-file part of `{test}`: it needs a non-root user");
    }
    root
}

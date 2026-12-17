//! Helpers shared by the tests: a fake engine runner and a home folder in a
//! temp directory.

use crate::cli::Cli;
use crate::desired::*;
use crate::dirs::EnvVars;
use crate::engine::{Output, RunError, Runner};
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
    std::fs::write(envs.join(file), text).unwrap();
    Machine { _t: t, home }
}

pub struct Ran {
    pub code: u8,
    pub out: String,
    pub err: String,
}

pub fn go(m: &Machine, runner: &dyn Runner, args: &[&str]) -> Ran {
    let cli = Cli::try_parse_from(std::iter::once("envctl").chain(args.iter().copied())).unwrap();
    let uid = std::fs::metadata(&m.home).unwrap().uid();
    let ctx = Context {
        vars: EnvVars {
            home: Some(m.home.clone()),
            ..EnvVars::default()
        },
        uid,
        platform: Platform::Linux,
        runner,
        fs: &StdFs,
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&cli, &ctx, &mut out, &mut err);
    Ran {
        code,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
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
        ssh: SshEntry {
            alias: "envctl-proj".into(),
        },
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

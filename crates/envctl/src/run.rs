//! Running a parsed command line against injected inputs and writers, so
//! tests do not spawn the binary.

use crate::cli::{Cli, Command, ValidateArgs};
use crate::dirs::{Dirs, EnvVars, check_folder};
use crate::engine::{Runner, engine_socket};
use crate::envfile::{EnvFile, Target};
use crate::report::{ErrorItem, Report};
use envctl_config::{HostFs, Inputs, Platform, Validated};
use std::io::{self, Write};

/// Everything a command reads from the machine, passed in.
pub struct Context<'a> {
    pub vars: EnvVars,
    /// The current user's id, for the owner check on envctl's folders.
    pub uid: u32,
    pub platform: Platform,
    pub runner: &'a dyn Runner,
    pub fs: &'a dyn HostFs,
}

/// The platform rules for an operating system name (`std::env::consts::OS`),
/// or the refusal.
pub fn platform_for_os(os: &str) -> std::result::Result<Platform, String> {
    match os {
        "linux" => Ok(Platform::Linux),
        "macos" => Ok(Platform::MacOs),
        other => Err(format!(
            "this platform (`{other}`) is not supported; refused, because envctl runs on Linux and macOS only"
        )),
    }
}

/// Run the command. Returns the exit code: 0 for success, 1 for refused or
/// failed. (2, a usage error, is clap's, before this is reached.)
pub fn run(cli: &Cli, ctx: &Context<'_>, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let written = match &cli.command {
        Command::Validate(args) => validate(args, ctx, out, err),
        other => writeln!(err, "envctl {}: not implemented yet", other.name()).map(|()| 1),
    };
    // If the output itself cannot be written (a closed pipe), there is
    // nothing more to say, and the command did not succeed.
    written.unwrap_or(1)
}

/// `envctl validate`: the exit code, or the failure to write the output.
fn validate(
    args: &ValidateArgs,
    ctx: &Context<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<u8> {
    let (report, name) = match check(&args.target, ctx) {
        Ok((v, name)) => (Report::accepted(&v), Some(name)),
        Err(errors) => (Report::refused(errors), None),
    };
    if args.json {
        report.write_json(out)?;
    } else {
        report.write_text(name.as_deref(), out, err)?;
    }
    Ok(u8::from(!report.ok))
}

/// Both stages, on this machine. The errors are everything refused.
fn check(
    target: &str,
    ctx: &Context<'_>,
) -> std::result::Result<(Validated, String), Vec<ErrorItem>> {
    let one = |path: &str, e: &dyn std::fmt::Display| vec![ErrorItem::refused(path, e)];

    let dirs = Dirs::resolve(&ctx.vars).map_err(|e| one("HOME", &e))?;
    // Before reading anything: someone who can write to these folders can
    // rewrite an environment's limits.
    check_folder(&dirs.config, "configuration folder", ctx.uid)
        .map_err(|e| one("config_dir", &e))?;
    check_folder(&dirs.state, "state folder", ctx.uid).map_err(|e| one("state_dir", &e))?;

    let target = Target::classify(target).map_err(|e| one("environment", &e))?;
    let file = EnvFile::load(&target, &dirs.config, ctx.uid).map_err(|e| one("environment", &e))?;
    let env = envctl_config::parse(&file.text).map_err(|errors| {
        errors
            .errors()
            .iter()
            .map(ErrorItem::from)
            .collect::<Vec<_>>()
    })?;
    file.check_name(&env.name).map_err(|e| one("name", &e))?;

    let mut inputs = Inputs::new(
        ctx.platform,
        &dirs.config,
        &dirs.state,
        &dirs.control_socket,
        &file.path,
    )
    .with_home(&dirs.home);
    if let Some(runtime) = &dirs.runtime_dir {
        inputs = inputs.with_xdg_runtime_dir(runtime);
    }
    if let Some(socket) = engine_socket(env.engine, ctx.runner) {
        inputs = inputs.with_engine_socket(socket);
    }
    let validated = envctl_config::validate(&env, &inputs, ctx.fs).map_err(|errors| {
        errors
            .errors()
            .iter()
            .map(ErrorItem::from)
            .collect::<Vec<_>>()
    })?;
    Ok((validated, env.name.as_str().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Output, RunError};
    use clap::Parser;
    use envctl_config::StdFs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    /// A runner that answers the connection query with a canned result.
    struct FakeRunner(Option<&'static str>);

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
    struct Machine {
        _t: tempfile::TempDir,
        home: PathBuf,
    }

    fn private(p: &Path) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn machine(file: &str, text: &str) -> Machine {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap().join("home");
        let envs = home.join(".config/envctl/environments");
        std::fs::create_dir_all(&envs).unwrap();
        std::fs::create_dir_all(home.join("code/secrets")).unwrap();
        private(&home.join(".config/envctl"));
        std::fs::write(envs.join(file), text).unwrap();
        Machine { _t: t, home }
    }

    struct Ran {
        code: u8,
        out: String,
        err: String,
    }

    fn go(m: &Machine, runner: &dyn Runner, args: &[&str]) -> Ran {
        let cli =
            Cli::try_parse_from(std::iter::once("envctl").chain(args.iter().copied())).unwrap();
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

    const NO_ENGINE: FakeRunner = FakeRunner(None);

    const GOOD: &str = r#"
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

    #[test]
    fn a_valid_file_exits_zero_and_prints_the_summary() {
        let m = machine("proj.toml", GOOD);
        let r = go(&m, &NO_ENGINE, &["validate", "proj"]);
        assert_eq!(r.code, 0, "stderr: {}", r.err);
        assert_eq!(r.err, "");
        let code = m.home.join("code");
        assert!(r.out.contains("proj"), "{}", r.out);
        assert!(r.out.contains("~/code"), "path as written: {}", r.out);
        assert!(
            r.out.contains(&code.display().to_string()),
            "resolved path: {}",
            r.out
        );
        assert!(r.out.contains("rw"), "{}", r.out);
        assert!(r.out.contains("/work"), "{}", r.out);
    }

    #[test]
    fn warnings_are_printed_on_stdout_and_the_exit_is_still_zero() {
        let m = machine("proj.toml", GOOD);
        let r = go(&m, &NO_ENGINE, &["validate", "proj"]);
        assert_eq!(r.code, 0);
        // No engine socket: validation warns it could not check it.
        assert!(r.out.contains("warning"), "{}", r.out);
        assert!(r.out.contains("inputs.engine_socket"), "{}", r.out);
    }

    #[test]
    fn a_unix_default_connection_removes_the_socket_warning() {
        let m = machine("proj.toml", GOOD);
        let sock = m.home.join("podman.sock");
        std::fs::write(&sock, b"").unwrap();
        let json = format!(
            r#"[{{"Name":"l","URI":"unix://{}","Default":true}}]"#,
            sock.display()
        );
        let runner = FakeRunner(Some(Box::leak(json.into_boxed_str())));
        let r = go(&m, &runner, &["validate", "proj"]);
        assert!(!r.out.contains("inputs.engine_socket"), "{}", r.out);
    }

    #[test]
    fn a_parse_error_exits_one_with_its_location() {
        let m = machine("proj.toml", "envctl = 1\nname = \"proj\"\nbogus = 1\n");
        let r = go(&m, &NO_ENGINE, &["validate", "proj"]);
        assert_eq!(r.code, 1);
        assert_eq!(r.out, "");
        assert!(r.err.contains("line 3"), "{}", r.err);
        assert!(r.err.contains("column"), "{}", r.err);
        assert!(r.err.contains("bogus"), "{}", r.err);
    }

    #[test]
    fn a_validation_error_exits_one() {
        let m = machine(
            "proj.toml",
            "envctl = 1\nname = \"proj\"\nmounts = [{ host = \"~\", at = \"/h\", mode = \"rw\" }]\n",
        );
        let r = go(&m, &NO_ENGINE, &["validate", "proj"]);
        assert_eq!(r.code, 1, "{}", r.out);
        assert!(r.err.contains("mounts[0].host"), "{}", r.err);
    }

    #[test]
    fn json_output_has_the_documented_fields() {
        let m = machine("proj.toml", GOOD);
        let r = go(&m, &NO_ENGINE, &["validate", "proj", "--json"]);
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(r.err, "");
        let v: serde_json::Value = serde_json::from_str(&r.out).unwrap();
        assert_eq!(v["schema"], 1);
        assert_eq!(v["ok"], true);
        assert_eq!(v["errors"], serde_json::json!([]));
        assert!(v["warnings"][0]["path"].is_string());
        assert!(v["warnings"][0]["message"].is_string());
        let mounts = v["mounts"].as_array().unwrap();
        assert_eq!(mounts.len(), 3);
        let code = m.home.join("code").display().to_string();
        assert_eq!(mounts[0]["mode"], "rw");
        assert_eq!(mounts[0]["at"], "/work");
        assert_eq!(mounts[0]["host"], "~/code");
        assert_eq!(mounts[0]["resolved"], code);
        assert_eq!(mounts[0]["kind"], "directory");
        assert_eq!(mounts[0]["credentials"], serde_json::json!([]));
        assert!(mounts[0]["to_create"].is_array());
        assert_eq!(mounts[1]["mode"], "hidden");
        assert_eq!(mounts[1]["resolved"], format!("{code}/secrets"));
        assert_eq!(mounts[1]["enclosing"], 0);
        assert_eq!(mounts[2]["mode"], "volume");
        assert!(mounts[2]["to_create"].is_array());
    }

    #[test]
    fn json_errors_carry_path_line_column_and_message() {
        let m = machine("proj.toml", "envctl = 1\nname = \"proj\"\nbogus = 1\n");
        let r = go(&m, &NO_ENGINE, &["validate", "proj", "--json"]);
        assert_eq!(r.code, 1);
        assert_eq!(r.err, "");
        let v: serde_json::Value = serde_json::from_str(&r.out).unwrap();
        assert_eq!(v["schema"], 1);
        assert_eq!(v["ok"], false);
        let e = &v["errors"][0];
        assert_eq!(e["line"], 3);
        assert!(e["column"].is_number());
        assert!(e["path"].is_string());
        assert!(e["message"].as_str().unwrap().contains("bogus"));
        assert_eq!(v["mounts"], serde_json::json!([]));
    }

    #[test]
    fn json_errors_without_a_position_leave_line_and_column_out() {
        let m = machine(
            "proj.toml",
            "envctl = 1\nname = \"proj\"\nmounts = [{ host = \"~\", at = \"/h\", mode = \"rw\" }]\n",
        );
        let r = go(&m, &NO_ENGINE, &["validate", "proj", "--json"]);
        assert_eq!(r.code, 1);
        let v: serde_json::Value = serde_json::from_str(&r.out).unwrap();
        let e = v["errors"][0].as_object().unwrap();
        assert_eq!(e["path"], "mounts[0].host");
        assert!(!e.contains_key("line") && !e.contains_key("column"));
    }

    #[test]
    fn a_name_mismatch_is_refused_by_name_and_allowed_by_path() {
        let m = machine("proj.toml", "envctl = 1\nname = \"other\"\n");
        let r = go(&m, &NO_ENGINE, &["validate", "proj"]);
        assert_eq!(r.code, 1);
        assert!(
            r.err.contains("other") && r.err.contains("proj"),
            "{}",
            r.err
        );
        let path = m.home.join(".config/envctl/environments/proj.toml");
        let r = go(&m, &NO_ENGINE, &["validate", &path.display().to_string()]);
        assert_eq!(r.code, 0, "{}", r.err);
    }

    #[test]
    fn a_missing_file_is_refused_and_named() {
        let m = machine("proj.toml", GOOD);
        let r = go(&m, &NO_ENGINE, &["validate", "nope"]);
        assert_eq!(r.code, 1);
        assert!(r.err.contains("nope.toml"), "{}", r.err);
    }

    #[test]
    fn a_bad_name_is_refused() {
        let m = machine("proj.toml", GOOD);
        let r = go(&m, &NO_ENGINE, &["validate", "Bad_Name"]);
        assert_eq!(r.code, 1);
        assert!(r.err.contains("Bad_Name"), "{}", r.err);
    }

    #[test]
    fn a_configuration_folder_others_can_write_is_refused_before_reading() {
        let m = machine("proj.toml", GOOD);
        let cfg = m.home.join(".config/envctl");
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o777)).unwrap();
        let r = go(&m, &NO_ENGINE, &["validate", "proj"]);
        assert_eq!(r.code, 1);
        assert_eq!(r.out, "");
        assert!(r.err.contains("configuration folder"), "{}", r.err);
        // Also when the file is given by path.
        let path = cfg.join("environments/proj.toml");
        let r = go(&m, &NO_ENGINE, &["validate", &path.display().to_string()]);
        assert_eq!(r.code, 1);
    }

    #[test]
    fn json_mode_reports_a_refused_lookup_as_a_json_error() {
        let m = machine("proj.toml", GOOD);
        let r = go(&m, &NO_ENGINE, &["validate", "nope", "--json"]);
        assert_eq!(r.code, 1);
        assert_eq!(r.err, "");
        let v: serde_json::Value = serde_json::from_str(&r.out).unwrap();
        assert_eq!(v["ok"], false);
        assert!(
            v["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains("nope.toml")
        );
    }

    #[test]
    fn home_unset_is_refused() {
        let m = machine("proj.toml", GOOD);
        let cli = Cli::try_parse_from(["envctl", "validate", "proj"]).unwrap();
        let ctx = Context {
            vars: EnvVars::default(),
            uid: 0,
            platform: Platform::Linux,
            runner: &NO_ENGINE,
            fs: &StdFs,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(run(&cli, &ctx, &mut out, &mut err), 1);
        assert!(String::from_utf8(err).unwrap().contains("HOME"));
        drop(m);
    }

    #[test]
    fn the_other_commands_are_not_implemented_yet() {
        let m = machine("proj.toml", GOOD);
        for args in [
            &["plan", "proj"][..],
            &["apply", "proj", "--yes"],
            &["up", "proj"],
            &["down", "proj"],
            &["status"],
        ] {
            let r = go(&m, &NO_ENGINE, args);
            assert_eq!(r.code, 1, "{args:?}");
            assert!(r.err.contains("not implemented yet"), "{args:?}: {}", r.err);
            assert!(r.err.contains(args[0]), "{args:?}: {}", r.err);
            assert_eq!(r.out, "");
        }
    }

    #[test]
    fn only_linux_and_macos_are_supported() {
        assert_eq!(platform_for_os("linux"), Ok(Platform::Linux));
        assert_eq!(platform_for_os("macos"), Ok(Platform::MacOs));
        let e = platform_for_os("windows").unwrap_err();
        assert!(e.contains("windows") && e.contains("Linux"), "{e}");
    }
}

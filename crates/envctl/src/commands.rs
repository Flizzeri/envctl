//! The `podman` command lines of the engine layer, each a pure function
//! that returns the arguments after `podman`. See `docs/engine.md`.

use crate::desired::{AccessName, DMount, Desired, KindName};
use crate::engine::EngineError;
use crate::names;
use crate::workspacefiles;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The kinds of resource envctl checks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Network,
    Volume,
    Secret,
    Container,
}

/// What is not in [`Desired`] and the workspace needs.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceInputs {
    /// The volume number of each `volume` mount, by its `at`.
    pub volumes: BTreeMap<String, u32>,
    /// The path of each hidden mount's note, by its `at`.
    pub hidden: BTreeMap<String, PathBuf>,
    /// The path of each redacted mount's copy, by its `at`.
    pub redacted: BTreeMap<String, PathBuf>,
    /// For each `rw` folder mount (by its `at`): the folder's `.claude`.
    pub project_claude: BTreeMap<String, ProjectClaude>,
    /// The folder of the generated files for the inside of the workspace.
    pub workspace_dir: Option<PathBuf>,
}

/// What goes at `<folder>/.claude`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectClaude {
    /// The folder has its own `.claude`.
    Own,
    /// It has none: this empty folder is mounted instead.
    Empty(PathBuf),
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

/// `--label` pairs for an environment.
fn label_args(env: &str) -> Vec<String> {
    names::labels(env)
        .into_iter()
        .flat_map(|l| ["--label".to_owned(), l])
        .collect()
}

pub fn network_create(env: &str, internal: bool) -> Vec<String> {
    let mut a = strings(&["network", "create"]);
    if internal {
        a.push("--internal".into());
    }
    a.extend(label_args(env));
    a.push(if internal {
        names::internal_network(env)
    } else {
        names::egress_network(env)
    });
    a
}

pub fn volume_create(env: &str, volume: &str) -> Vec<String> {
    let mut a = strings(&["volume", "create"]);
    a.extend(label_args(env));
    a.push(volume.to_owned());
    a
}

pub fn secret_create(env: &str, secret: &str, file: &Path) -> Vec<String> {
    let mut a = strings(&["secret", "create"]);
    a.extend(label_args(env));
    a.push(secret.to_owned());
    a.push(file.display().to_string());
    a
}

/// A value for `--mount`. It is split on commas, so one that holds a comma,
/// a quote or a control character could add options of its own.
fn mount_value<'a>(what: &'static str, value: &'a Path) -> Result<&'a str, EngineError> {
    let text = value
        .to_str()
        .filter(|t| !t.is_empty() && !t.chars().any(|c| c == ',' || c == '"' || c.is_control()));
    text.ok_or_else(|| EngineError::Unsafe {
        what,
        value: value.display().to_string(),
        why: "it is not UTF-8 text, or holds a comma, a quote or a control character, which would change what `--mount` means",
    })
}

fn bind(src: &Path, dst: &str, read_only: bool) -> Result<[String; 2], EngineError> {
    let src = mount_value("mount source", src)?;
    let dst = mount_value("mount target", Path::new(dst))?;
    let ro = if read_only { ",ro" } else { "" };
    Ok([
        "--mount".into(),
        format!("type=bind,src={src},dst={dst}{ro}"),
    ])
}

pub fn proxy_run(env: &str, state_dir: &Path) -> Result<Vec<String>, EngineError> {
    let policy = state_dir.join(env).join("egress");
    let mut a = strings(&["run", "-d", "--name"]);
    a.push(names::proxy(env));
    a.extend(strings(&["--network"]));
    a.push(format!(
        "{}:alias={}",
        names::internal_network(env),
        names::PROXY_ALIAS
    ));
    a.push("--network".into());
    a.push(names::egress_network(env));
    a.extend(strings(&[
        "--read-only",
        "--cap-drop",
        "all",
        "--security-opt",
        "no-new-privileges",
        "--user",
        "65532:65532",
        "--pids-limit",
        "256",
    ]));
    a.extend(bind(&policy, "/etc/envctl", true)?);
    a.extend(label_args(env));
    a.push(names::PROXY_IMAGE.into());
    a.extend(strings(&[
        "--listen",
        "0.0.0.0:3128",
        "--policy",
        "/etc/envctl/policy.toml",
    ]));
    Ok(a)
}

/// How many folders deep a container path is.
fn depth(at: &str) -> usize {
    at.split('/').filter(|c| !c.is_empty()).count()
}

fn missing<T>(what: &str, at: &str) -> Result<T, EngineError> {
    Err(EngineError::MissingInput(format!("{what} for `{at}`")))
}

pub fn workspace_run(
    env: &str,
    desired: &Desired,
    inputs: &WorkspaceInputs,
) -> Result<Vec<String>, EngineError> {
    let mut a = strings(&["run", "-d", "--name"]);
    a.push(names::workspace(env));
    a.extend(strings(&["--hostname"]));
    a.push(format!("envctl-{env}"));
    a.push("--init".into());
    a.push("--network".into());
    a.push(names::internal_network(env));
    a.extend(strings(&[
        "--userns",
        "keep-id:uid=1000,gid=1000",
        "--cap-drop",
        "all",
        "--cap-add",
        "SETUID",
        "--cap-add",
        "SETGID",
        "--cap-add",
        "SYS_CHROOT",
        "--cap-add",
        "CHOWN",
        "--security-opt",
        "no-new-privileges",
        "--security-opt",
        "proc-opts=hidepid=2",
    ]));
    let proxy_url = format!("http://{}:3128", names::PROXY_ALIAS);
    for key in ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"] {
        a.push("--env".into());
        a.push(format!("{key}={proxy_url}"));
    }
    for key in ["NO_PROXY", "no_proxy"] {
        a.push("--env".into());
        a.push(format!("{key}=localhost,127.0.0.1"));
    }

    // Parents before children; the sort is stable, so ties keep file order.
    let mut mounts: Vec<&DMount> = desired.workspace.mounts.iter().collect();
    mounts.sort_by_key(|m| depth(m.at()));
    for m in mounts {
        match m {
            DMount::Bind {
                at,
                access,
                resolved,
                kind,
                ..
            } => {
                let ro = *access == AccessName::Ro;
                a.extend(bind(Path::new(resolved), at, ro)?);
                if !ro && *kind == KindName::Directory {
                    let claude_at = format!("{}/.claude", at.trim_end_matches('/'));
                    let Some(claude) = inputs.project_claude.get(at) else {
                        return missing("the state of the project's `.claude`", at);
                    };
                    let src = match claude {
                        ProjectClaude::Own => Path::new(resolved).join(".claude"),
                        ProjectClaude::Empty(p) => p.clone(),
                    };
                    a.extend(bind(&src, &claude_at, true)?);
                }
            }
            DMount::Volume { at } => {
                let Some(n) = inputs.volumes.get(at) else {
                    return missing("a volume number", at);
                };
                let dst = mount_value("mount target", Path::new(at))?;
                a.push("--mount".into());
                a.push(format!(
                    "type=volume,src={},dst={dst}",
                    names::volume(env, *n)
                ));
            }
            DMount::Hidden { at, .. } => {
                let Some(note) = inputs.hidden.get(at) else {
                    return missing("the path of a note", at);
                };
                a.extend(bind(note, at, true)?);
            }
            DMount::Redacted { at, .. } => {
                let Some(copy) = inputs.redacted.get(at) else {
                    return missing("the path of a redacted copy", at);
                };
                a.extend(bind(copy, at, true)?);
            }
        }
    }

    // The generated files for the inside of the workspace, after the user's
    // mounts, so that none of them can cover one.
    let Some(files) = &inputs.workspace_dir else {
        return Err(EngineError::MissingInput(
            "the folder of the workspace's generated files".into(),
        ));
    };
    for (file, at) in [
        (workspacefiles::SSHD_FILE, workspacefiles::SSHD_AT),
        (
            workspacefiles::INSTRUCTIONS_FILE,
            workspacefiles::INSTRUCTIONS_AT,
        ),
        (
            workspacefiles::WORKSPACE_JSON_FILE,
            workspacefiles::WORKSPACE_JSON_AT,
        ),
    ] {
        a.extend(bind(&files.join(file), at, true)?);
    }

    a.push("--secret".into());
    a.push(format!(
        "{},target=/etc/ssh/envctl-host-keys/ssh_host_ed25519_key,uid=0,gid=0,mode=0400",
        names::hostkey_secret(env)
    ));
    a.push("--secret".into());
    a.push(format!(
        "{},target=/etc/ssh/authorized_keys/claude,uid=0,gid=0,mode=0444",
        names::authkey_secret(env)
    ));
    a.push("--mount".into());
    a.push(format!(
        "type=volume,src={},dst=/home/claude/.claude",
        names::claude_volume(env)
    ));
    a.extend(label_args(env));
    a.push(desired.workspace.image.clone());
    a.extend(strings(&["sleep", "infinity"]));
    Ok(a)
}

/// The runner binary inside the workspace image.
const RUNNER_BIN: &str = "/usr/local/sbin/envctl-runner";

pub fn exec_runner(env: &str) -> Vec<String> {
    let mut a = strings(&["exec", "-d", "-u", "root"]);
    a.push(names::workspace(env));
    a.push(RUNNER_BIN.into());
    a
}

/// `podman exec -u <user> <workspace> <command>`.
fn exec_in(env: &str, user: &str, command: &[&str]) -> Vec<String> {
    let mut a = strings(&["exec", "-u", user]);
    a.push(names::workspace(env));
    a.extend(strings(command));
    a
}

/// Who owns `at` inside the workspace: prints the numeric user id.
pub fn volume_owner(env: &str, at: &str) -> Vec<String> {
    exec_in(env, "root", &["stat", "-c", "%u", at])
}

/// Hand `at` to `agent`, as root. Root has `CHOWN` but not `FOWNER`.
pub fn volume_chown(env: &str, at: &str) -> Vec<String> {
    exec_in(env, "root", &["chown", "agent:agent", at])
}

/// Set the mode of `at` to `2775`, as `agent`, who owns it by now.
pub fn volume_chmod(env: &str, at: &str) -> Vec<String> {
    exec_in(env, "agent", &["chmod", "2775", at])
}

pub fn kill_hup(env: &str) -> Vec<String> {
    let mut a = strings(&["kill", "--signal", "HUP"]);
    a.push(names::proxy(env));
    a
}

pub fn stop(container: &str, seconds: u32) -> Vec<String> {
    vec![
        "stop".into(),
        "-t".into(),
        seconds.to_string(),
        container.to_owned(),
    ]
}

pub fn start(container: &str) -> Vec<String> {
    vec!["start".into(), container.to_owned()]
}

pub fn rm(container: &str) -> Vec<String> {
    vec!["rm".into(), container.to_owned()]
}

/// `podman secret rm`.
pub fn secret_rm(secret: &str) -> Vec<String> {
    vec!["secret".into(), "rm".into(), secret.to_owned()]
}

/// What a container logged since `since_secs` (Unix time).
pub fn logs_since(container: &str, since_secs: u64) -> Vec<String> {
    vec![
        "logs".into(),
        "--since".into(),
        since_secs.to_string(),
        container.to_owned(),
    ]
}

/// Ask the runner whether one is listening, inside the workspace: it exits
/// 0 when a runner accepts the connection. A socket file alone proves
/// nothing, because it outlives a stopped container.
pub fn runner_probe(env: &str) -> Vec<String> {
    let mut a = strings(&["exec", "-u", "root"]);
    a.push(names::workspace(env));
    a.push(RUNNER_BIN.into());
    a.push("--probe".into());
    a
}

pub fn image_exists(image: &str) -> Vec<String> {
    vec!["image".into(), "exists".into(), image.to_owned()]
}

pub fn ps(env: &str) -> Vec<String> {
    vec![
        "ps".into(),
        "-a".into(),
        "--filter".into(),
        format!("label={}={env}", names::LABEL_ENV),
        "--format".into(),
        "json".into(),
    ]
}

/// Every container envctl made, for any environment.
pub fn ps_all() -> Vec<String> {
    vec![
        "ps".into(),
        "-a".into(),
        "--filter".into(),
        format!("label={}", names::LABEL_MANAGED),
        "--format".into(),
        "json".into(),
    ]
}

impl Kind {
    /// The word `podman` uses for it, which is also what is shown.
    pub fn word(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Volume => "volume",
            Self::Secret => "secret",
            Self::Container => "container",
        }
    }
}

pub fn exists(kind: Kind, name: &str) -> Vec<String> {
    vec![kind.word().into(), "exists".into(), name.to_owned()]
}

pub fn inspect(kind: Kind, name: &str) -> Vec<String> {
    vec![
        kind.word().into(),
        "inspect".into(),
        "--format".into(),
        "json".into(),
        name.to_owned(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desired::{AccessName, DMount, KindName};
    use crate::testutil::sample;

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn networks_carry_the_labels_and_the_internal_one_has_no_route_out() {
        assert_eq!(
            network_create("p", true),
            v(&[
                "network",
                "create",
                "--internal",
                "--label",
                "envctl.env=p",
                "--label",
                "envctl.managed=1",
                "envctl-p-int"
            ])
        );
        assert_eq!(
            network_create("p", false),
            v(&[
                "network",
                "create",
                "--label",
                "envctl.env=p",
                "--label",
                "envctl.managed=1",
                "envctl-p-out"
            ])
        );
    }

    #[test]
    fn volumes_and_secrets_carry_the_labels() {
        assert_eq!(
            volume_create("p", "envctl-p-vol-1"),
            v(&[
                "volume",
                "create",
                "--label",
                "envctl.env=p",
                "--label",
                "envctl.managed=1",
                "envctl-p-vol-1"
            ])
        );
        assert_eq!(
            secret_create("p", "envctl-p-hostkey", Path::new("/st/p/host")),
            v(&[
                "secret",
                "create",
                "--label",
                "envctl.env=p",
                "--label",
                "envctl.managed=1",
                "envctl-p-hostkey",
                "/st/p/host"
            ])
        );
    }

    #[test]
    fn the_proxy_is_exactly_the_spec() {
        assert_eq!(
            proxy_run("p", Path::new("/st")).unwrap(),
            v(&[
                "run",
                "-d",
                "--name",
                "envctl-p-proxy",
                "--network",
                "envctl-p-int:alias=envctl-proxy",
                "--network",
                "envctl-p-out",
                "--read-only",
                "--cap-drop",
                "all",
                "--security-opt",
                "no-new-privileges",
                "--user",
                "65532:65532",
                "--pids-limit",
                "256",
                "--mount",
                "type=bind,src=/st/p/egress,dst=/etc/envctl,ro",
                "--label",
                "envctl.env=p",
                "--label",
                "envctl.managed=1",
                "localhost/envctl-egress-proxy:dev",
                "--listen",
                "0.0.0.0:3128",
                "--policy",
                "/etc/envctl/policy.toml",
            ])
        );
    }

    #[test]
    fn a_state_folder_that_could_add_mount_options_is_refused() {
        for bad in ["/st,rw", "/st\"x", "/st\nx"] {
            let e = proxy_run("p", Path::new(bad)).unwrap_err();
            assert!(matches!(e, EngineError::Unsafe { .. }), "{bad}: {e}");
        }
    }

    fn inputs() -> WorkspaceInputs {
        WorkspaceInputs {
            volumes: [("/home/agent/.cache".to_owned(), 2)].into(),
            hidden: [("/work/secrets".to_owned(), PathBuf::from("/st/p/notes/1"))].into(),
            redacted: [("/work/.env".to_owned(), PathBuf::from("/st/p/redacted/2"))].into(),
            project_claude: [(
                "/work".to_owned(),
                ProjectClaude::Empty(PathBuf::from("/st/p/empty-claude")),
            )]
            .into(),
            workspace_dir: Some(PathBuf::from("/st/p/workspace")),
        }
    }

    fn head() -> Vec<&'static str> {
        vec![
            "run",
            "-d",
            "--name",
            "envctl-proj-ws",
            "--hostname",
            "envctl-proj",
            "--init",
            "--network",
            "envctl-proj-int",
            "--userns",
            "keep-id:uid=1000,gid=1000",
            "--cap-drop",
            "all",
            "--cap-add",
            "SETUID",
            "--cap-add",
            "SETGID",
            "--cap-add",
            "SYS_CHROOT",
            "--cap-add",
            "CHOWN",
            "--security-opt",
            "no-new-privileges",
            "--security-opt",
            "proc-opts=hidepid=2",
            "--env",
            "HTTPS_PROXY=http://envctl-proxy:3128",
            "--env",
            "HTTP_PROXY=http://envctl-proxy:3128",
            "--env",
            "https_proxy=http://envctl-proxy:3128",
            "--env",
            "http_proxy=http://envctl-proxy:3128",
            "--env",
            "NO_PROXY=localhost,127.0.0.1",
            "--env",
            "no_proxy=localhost,127.0.0.1",
        ]
    }

    fn tail() -> Vec<&'static str> {
        vec![
            "--mount",
            "type=bind,src=/st/p/workspace/sshd.conf,dst=/etc/ssh/sshd_config.d/00-envctl.conf,ro",
            "--mount",
            "type=bind,src=/st/p/workspace/CLAUDE.md,dst=/etc/claude-code/CLAUDE.md,ro",
            "--mount",
            "type=bind,src=/st/p/workspace/workspace.json,dst=/etc/envctl/workspace.json,ro",
            "--secret",
            "envctl-proj-hostkey,target=/etc/ssh/envctl-host-keys/ssh_host_ed25519_key,uid=0,gid=0,mode=0400",
            "--secret",
            "envctl-proj-authkey,target=/etc/ssh/authorized_keys/claude,uid=0,gid=0,mode=0444",
            "--mount",
            "type=volume,src=envctl-proj-claude,dst=/home/claude/.claude",
            "--label",
            "envctl.env=proj",
            "--label",
            "envctl.managed=1",
            "localhost/envctl-workspace:dev",
            "sleep",
            "infinity",
        ]
    }

    #[test]
    fn the_workspace_is_the_spec_with_mounts_by_depth_and_claude_after_its_folder() {
        let mut want = head();
        want.extend([
            "--mount",
            "type=bind,src=/home/a/code,dst=/work",
            "--mount",
            "type=bind,src=/st/p/empty-claude,dst=/work/.claude,ro",
            "--mount",
            "type=bind,src=/st/p/notes/1,dst=/work/secrets,ro",
            "--mount",
            "type=bind,src=/st/p/redacted/2,dst=/work/.env,ro",
            "--mount",
            "type=volume,src=envctl-proj-vol-2,dst=/home/agent/.cache",
        ]);
        want.extend(tail());
        assert_eq!(
            workspace_run("proj", &sample(), &inputs()).unwrap(),
            v(&want)
        );
    }

    #[test]
    fn parents_come_first_and_ties_keep_file_order() {
        let mut d = sample();
        d.workspace.mounts.reverse();
        let r = workspace_run("proj", &d, &inputs()).unwrap();
        let mounts: Vec<&str> = r
            .iter()
            .filter(|a| a.starts_with("type="))
            .map(String::as_str)
            .collect();
        assert_eq!(
            mounts,
            [
                "type=bind,src=/home/a/code,dst=/work",
                "type=bind,src=/st/p/empty-claude,dst=/work/.claude,ro",
                // file order among equals: redacted was listed before hidden
                "type=bind,src=/st/p/redacted/2,dst=/work/.env,ro",
                "type=bind,src=/st/p/notes/1,dst=/work/secrets,ro",
                "type=volume,src=envctl-proj-vol-2,dst=/home/agent/.cache",
                "type=bind,src=/st/p/workspace/sshd.conf,dst=/etc/ssh/sshd_config.d/00-envctl.conf,ro",
                "type=bind,src=/st/p/workspace/CLAUDE.md,dst=/etc/claude-code/CLAUDE.md,ro",
                "type=bind,src=/st/p/workspace/workspace.json,dst=/etc/envctl/workspace.json,ro",
                "type=volume,src=envctl-proj-claude,dst=/home/claude/.claude",
            ]
        );
    }

    #[test]
    fn a_folder_with_its_own_claude_mounts_it_read_only() {
        let mut i = inputs();
        i.project_claude.insert("/work".into(), ProjectClaude::Own);
        let r = workspace_run("proj", &sample(), &i).unwrap();
        assert!(
            r.contains(&"type=bind,src=/home/a/code/.claude,dst=/work/.claude,ro".to_owned()),
            "{r:?}"
        );
    }

    #[test]
    fn a_read_only_bind_is_ro_and_a_read_only_folder_gets_no_claude_mount() {
        let mut d = sample();
        d.workspace.mounts = vec![DMount::Bind {
            at: "/ref".into(),
            access: AccessName::Ro,
            host: "/r".into(),
            resolved: "/r".into(),
            kind: KindName::Directory,
            sensitive: false,
            credentials: vec![],
        }];
        let only_files = WorkspaceInputs {
            workspace_dir: inputs().workspace_dir,
            ..WorkspaceInputs::default()
        };
        let r = workspace_run("proj", &d, &only_files).unwrap();
        assert!(
            r.contains(&"type=bind,src=/r,dst=/ref,ro".to_owned()),
            "{r:?}"
        );
        assert!(!r.iter().any(|a| a.contains(".claude,ro")), "{r:?}");
    }

    #[test]
    fn a_file_mount_that_is_rw_gets_no_claude_mount() {
        let mut d = sample();
        d.workspace.mounts = vec![DMount::Bind {
            at: "/f".into(),
            access: AccessName::Rw,
            host: "/f".into(),
            resolved: "/f".into(),
            kind: KindName::File,
            sensitive: false,
            credentials: vec![],
        }];
        let only_files = WorkspaceInputs {
            workspace_dir: inputs().workspace_dir,
            ..WorkspaceInputs::default()
        };
        let r = workspace_run("proj", &d, &only_files).unwrap();
        assert!(r.contains(&"type=bind,src=/f,dst=/f".to_owned()), "{r:?}");
        assert!(!r.iter().any(|a| a.contains("/f/.claude")), "{r:?}");
    }

    #[test]
    fn a_missing_input_is_refused_not_guessed() {
        for strip in 0..5 {
            let mut i = inputs();
            match strip {
                0 => i.volumes.clear(),
                1 => i.hidden.clear(),
                2 => i.redacted.clear(),
                3 => i.project_claude.clear(),
                _ => i.workspace_dir = None,
            }
            let e = workspace_run("proj", &sample(), &i).unwrap_err();
            assert!(matches!(e, EngineError::MissingInput(_)), "{strip}: {e}");
        }
    }

    #[test]
    fn a_path_that_could_add_mount_options_is_refused() {
        let mut i = inputs();
        i.hidden
            .insert("/work/secrets".into(), PathBuf::from("/st/n,rw"));
        let e = workspace_run("proj", &sample(), &i).unwrap_err();
        assert!(matches!(e, EngineError::Unsafe { .. }), "{e}");
    }

    #[test]
    fn the_small_commands() {
        assert_eq!(
            exec_runner("p"),
            v(&[
                "exec",
                "-d",
                "-u",
                "root",
                "envctl-p-ws",
                "/usr/local/sbin/envctl-runner"
            ])
        );
        assert_eq!(
            kill_hup("p"),
            v(&["kill", "--signal", "HUP", "envctl-p-proxy"])
        );
        assert_eq!(
            stop("envctl-p-ws", 10),
            v(&["stop", "-t", "10", "envctl-p-ws"])
        );
        assert_eq!(start("envctl-p-ws"), v(&["start", "envctl-p-ws"]));
        assert_eq!(rm("envctl-p-ws"), v(&["rm", "envctl-p-ws"]));
        assert_eq!(
            ps("p"),
            v(&[
                "ps",
                "-a",
                "--filter",
                "label=envctl.env=p",
                "--format",
                "json"
            ])
        );
    }

    #[test]
    fn preparing_a_volume_is_a_stat_a_chown_as_root_and_a_chmod_as_agent() {
        assert_eq!(
            volume_owner("p", "/work/node_modules"),
            v(&[
                "exec",
                "-u",
                "root",
                "envctl-p-ws",
                "stat",
                "-c",
                "%u",
                "/work/node_modules"
            ])
        );
        assert_eq!(
            volume_chown("p", "/work/node_modules"),
            v(&[
                "exec",
                "-u",
                "root",
                "envctl-p-ws",
                "chown",
                "agent:agent",
                "/work/node_modules"
            ])
        );
        assert_eq!(
            volume_chmod("p", "/work/node_modules"),
            v(&[
                "exec",
                "-u",
                "agent",
                "envctl-p-ws",
                "chmod",
                "2775",
                "/work/node_modules"
            ])
        );
    }

    #[test]
    fn every_container_envctl_made_is_listed_by_the_managed_label() {
        assert_eq!(
            ps_all(),
            v(&[
                "ps",
                "-a",
                "--filter",
                "label=envctl.managed=1",
                "--format",
                "json"
            ])
        );
    }

    #[test]
    fn exists_and_inspect_for_each_kind() {
        for (kind, word) in [
            (Kind::Network, "network"),
            (Kind::Volume, "volume"),
            (Kind::Secret, "secret"),
            (Kind::Container, "container"),
        ] {
            assert_eq!(exists(kind, "n"), v(&[word, "exists", "n"]));
            assert_eq!(
                inspect(kind, "n"),
                v(&[word, "inspect", "--format", "json", "n"])
            );
        }
    }

    #[test]
    fn removing_a_secret_and_asking_whether_an_image_exists() {
        assert_eq!(
            secret_rm("envctl-p-hostkey"),
            v(&["secret", "rm", "envctl-p-hostkey"])
        );
        assert_eq!(
            image_exists("localhost/envctl-egress-proxy:dev"),
            v(&["image", "exists", "localhost/envctl-egress-proxy:dev"])
        );
    }

    #[test]
    fn the_proxy_log_is_read_from_a_time() {
        assert_eq!(
            logs_since("envctl-p-proxy", 1_700_000_000),
            v(&["logs", "--since", "1700000000", "envctl-p-proxy"])
        );
    }

    #[test]
    fn the_runner_is_probed_inside_the_workspace_as_root() {
        assert_eq!(
            runner_probe("p"),
            v(&[
                "exec",
                "-u",
                "root",
                "envctl-p-ws",
                "/usr/local/sbin/envctl-runner",
                "--probe"
            ])
        );
    }
}

//! On macOS, containers run in Podman's virtual machine. What envctl needs
//! from it: the host-side API socket and the shared folders. Read with
//! `podman machine inspect`, which changes nothing. See "On macOS: the
//! Podman machine" in `docs/engine.md`.

use crate::desired::{DMount, Desired};
use crate::engine::{ASK_LIMIT, EngineError, Runner, ask_podman};
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};

/// The default connection's Podman machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    pub name: String,
    /// The host-side API socket (`ConnectionInfo.PodmanSocket.Path`).
    pub socket: PathBuf,
    /// The host folders the machine shares (`Mounts[].Source`).
    pub shared: Vec<PathBuf>,
}

impl Machine {
    /// Whether `path` is a shared folder or inside one. Only an absolute
    /// path with no `..` can be: that is the one place a lexical check is
    /// sound. Validation has already resolved the paths it passes.
    pub fn shares(&self, path: &Path) -> bool {
        if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
            return false;
        }
        self.shared.iter().any(|dir| {
            path.starts_with(dir) || dir.canonicalize().is_ok_and(|real| path.starts_with(real))
        })
    }

    /// The shared folders, for a message.
    pub fn shared_list(&self) -> String {
        if self.shared.is_empty() {
            return "none".into();
        }
        let dirs: Vec<_> = self
            .shared
            .iter()
            .map(|d| d.display().to_string())
            .collect();
        dirs.join(", ")
    }
}

/// One entry of `podman system connection list --format json`.
#[derive(Deserialize)]
struct Connection {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "IsMachine", default)]
    is_machine: bool,
    #[serde(rename = "Default", default)]
    default: bool,
}

/// What is read of `podman machine inspect`.
#[derive(Deserialize)]
struct Inspect {
    #[serde(rename = "ConnectionInfo")]
    connection: ConnectionInfo,
    #[serde(rename = "Mounts")]
    mounts: Vec<MountInfo>,
}

#[derive(Deserialize)]
struct ConnectionInfo {
    #[serde(rename = "PodmanSocket")]
    socket: Socket,
}

#[derive(Deserialize)]
struct Socket {
    #[serde(rename = "Path")]
    path: PathBuf,
}

#[derive(Deserialize)]
struct MountInfo {
    #[serde(rename = "Source")]
    source: PathBuf,
}

/// Read the default connection's machine. Only `system connection list` and
/// `machine inspect` are run; nothing is changed.
pub fn machine(runner: &dyn Runner) -> Result<Machine, EngineError> {
    // Whatever goes wrong is "the machine could not be read", with the cause.
    let ask = |args: &[&str]| {
        ask_podman(runner, args, ASK_LIMIT).map_err(|e| match e {
            EngineError::NotAnswering { command, reason } => {
                EngineError::Machine(format!("`{command}`: {reason}"))
            }
            other => other,
        })
    };
    let bad = |what: &str, why: String| EngineError::Machine(format!("{what}: {why}"));
    let list = ask(&["system", "connection", "list", "--format", "json"])?;
    let connections: Vec<Connection> = serde_json::from_slice(&list)
        .map_err(|e| bad("the connection list is not readable", e.to_string()))?;
    let default = connections
        .into_iter()
        .find(|c| c.default)
        .ok_or_else(|| bad("the connection list", "it has no default connection".into()))?;
    if !default.is_machine || default.name.is_empty() || default.name.starts_with('-') {
        return Err(bad(
            "the default connection",
            format!("`{}` is not a Podman machine", default.name),
        ));
    }
    let text = ask(&["machine", "inspect", &default.name])?;
    let inspected: Vec<Inspect> = serde_json::from_slice(&text)
        .map_err(|e| bad("`podman machine inspect` is not readable", e.to_string()))?;
    let [inspected] = <[Inspect; 1]>::try_from(inspected).map_err(|v| {
        bad(
            "`podman machine inspect`",
            format!("it described {} machines, not one", v.len()),
        )
    })?;
    let socket = inspected.connection.socket.path;
    if !socket.is_absolute() {
        return Err(bad(
            "`ConnectionInfo.PodmanSocket.Path`",
            format!("`{}` is not an absolute path", socket.display()),
        ));
    }
    let mut shared = Vec::new();
    for m in inspected.mounts {
        if !m.source.is_absolute() {
            return Err(bad(
                "`Mounts[].Source`",
                format!("`{}` is not an absolute path", m.source.display()),
            ));
        }
        shared.push(m.source);
    }
    Ok(Machine {
        name: default.name,
        socket,
        shared,
    })
}

/// Everything in `desired` the machine cannot reach, with the path each
/// refusal is about. Hidden and redacted mounts need no check: their
/// sources live in the state folder, which is checked.
pub fn unreachable(
    machine: &Machine,
    desired: &Desired,
    state: &Path,
) -> Vec<(String, EngineError)> {
    let mut found = Vec::new();
    let shared = machine.shared_list();
    if !machine.shares(state) {
        found.push((
            "state_dir".to_owned(),
            EngineError::StateOutsideShared {
                path: state.display().to_string(),
                shared: shared.clone(),
            },
        ));
    }
    for m in &desired.workspace.mounts {
        if let DMount::Bind {
            at, host, resolved, ..
        } = m
            && !machine.shares(Path::new(resolved))
        {
            found.push((
                format!("mount at {at}"),
                EngineError::MountOutsideShared {
                    at: at.clone(),
                    host: host.clone(),
                    resolved: resolved.clone(),
                    shared: shared.clone(),
                },
            ));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{Reply, Script, sample};

    const CONNECTIONS: &str = r#"[
    {"Name":"envctl","URI":"ssh://core@127.0.0.1:49657/run/user/503/podman/podman.sock","Identity":"/Users/a/.local/share/containers/podman/machine/machine","IsMachine":true,"Default":true,"ReadWrite":true},
    {"Name":"envctl-root","URI":"ssh://root@127.0.0.1:49657/run/podman/podman.sock","Identity":"/Users/a/.local/share/containers/podman/machine/machine","IsMachine":true,"Default":false,"ReadWrite":true}
]"#;

    /// Trimmed from `podman machine inspect`. `Mounts` is as the machine's
    /// own configuration file has it.
    const INSPECT: &str = r#"[{
  "ConfigDir": {"Path": "/Users/a/.config/containers/podman/machine/applehv"},
  "ConnectionInfo": {
    "PodmanSocket": {"Path": "/var/folders/xy/T/podman/envctl-api.sock"},
    "PodmanPipe": null
  },
  "Created": "2026-12-14T13:24:31.090932+01:00",
  "Name": "envctl",
  "Resources": {"CPUs": 6, "DiskSize": 100, "Memory": 2048, "USBs": []},
  "State": "running",
  "Rootful": false,
  "Mounts": [
    {"OriginalInput":"","ReadOnly":false,"Source":"/Users/a/Projects","Tag":"t","Target":"/Users/a/Projects","Type":"virtiofs","VSockNumber":null},
    {"OriginalInput":"","ReadOnly":false,"Source":"/Users/a/.local/state","Tag":"u","Target":"/Users/a/.local/state","Type":"virtiofs","VSockNumber":null}
  ]
}]"#;

    const LIST: &[&str] = &["system", "connection", "list", "--format", "json"];

    fn script() -> Script {
        Script::new().on(LIST, Reply::Says(CONNECTIONS.into())).on(
            &["machine", "inspect", "envctl"],
            Reply::Says(INSPECT.into()),
        )
    }

    fn refused(s: &Script) -> String {
        machine(s).unwrap_err().to_string()
    }

    fn with_inspect(text: &str) -> Script {
        Script::new()
            .on(LIST, Reply::Says(CONNECTIONS.into()))
            .on(&["machine", "inspect", "envctl"], Reply::Says(text.into()))
    }

    #[test]
    fn it_reads_the_socket_and_the_shared_folders_of_the_default_connections_machine() {
        let m = machine(&script()).unwrap();
        assert_eq!(m.name, "envctl");
        assert_eq!(
            m.socket,
            Path::new("/var/folders/xy/T/podman/envctl-api.sock")
        );
        assert_eq!(
            m.shared,
            [
                Path::new("/Users/a/Projects"),
                Path::new("/Users/a/.local/state")
            ]
        );
    }

    #[test]
    fn it_runs_nothing_but_the_connection_list_and_the_machine_inspect() {
        let s = script();
        machine(&s).unwrap();
        assert_eq!(
            s.commands(),
            [
                vec!["system", "connection", "list", "--format", "json"],
                vec!["machine", "inspect", "envctl"],
            ]
        );
        assert!(s.calls.borrow().iter().all(|c| c.0 == "podman"));
    }

    #[test]
    fn the_machine_is_named_by_the_default_connection_not_the_first() {
        let list = r#"[
          {"Name":"a","URI":"ssh://x","IsMachine":true,"Default":false},
          {"Name":"b","URI":"ssh://x","IsMachine":true,"Default":true}]"#;
        let s = Script::new()
            .on(LIST, Reply::Says(list.into()))
            .on(&["machine", "inspect", "b"], Reply::Says(INSPECT.into()));
        assert!(machine(&s).is_ok());
        assert_eq!(s.commands()[1], ["machine", "inspect", "b"]);
    }

    #[test]
    fn a_default_connection_that_is_not_a_machine_is_refused() {
        let list = r#"[{"Name":"r","URI":"ssh://x","IsMachine":false,"Default":true}]"#;
        let e = refused(&Script::new().on(LIST, Reply::Says(list.into())));
        assert!(e.contains("not a Podman machine"), "{e}");
    }

    #[test]
    fn a_machine_name_that_could_be_an_option_is_refused_and_never_passed_on() {
        let list = r#"[{"Name":"--rootful","URI":"ssh://x","IsMachine":true,"Default":true}]"#;
        let s = Script::new().on(LIST, Reply::Says(list.into()));
        assert!(refused(&s).contains("not a Podman machine"));
        assert_eq!(s.commands().len(), 1);
    }

    #[test]
    fn no_default_connection_and_unreadable_lists_are_refused() {
        for bad in [
            "[]",
            "",
            "{}",
            r#"[{"Name":"a","Default":false,"IsMachine":true}]"#,
        ] {
            let e = refused(&Script::new().on(LIST, Reply::Says(bad.into())));
            assert!(e.contains("Podman machine could not be read"), "{bad}: {e}");
        }
        let e = refused(&Script::new().on(LIST, Reply::TimedOut));
        assert!(
            e.contains("could not be read") && e.contains("did not finish"),
            "{e}"
        );
    }

    #[test]
    fn a_failing_inspect_is_refused() {
        let s = Script::new()
            .on(LIST, Reply::Says(CONNECTIONS.into()))
            .on(&["machine", "inspect"], Reply::Fails("no such vm".into()));
        let e = refused(&s);
        assert!(
            e.contains("machine inspect envctl") && e.contains("no such vm"),
            "{e}"
        );
        let s = Script::new().on(LIST, Reply::Says(CONNECTIONS.into()));
        assert!(machine(&s).is_err());
    }

    #[test]
    fn an_inspect_that_lacks_what_is_needed_is_refused() {
        for bad in [
            "",
            "[]",
            "{}",
            r#"[{"Mounts":[]}]"#,
            r#"[{"ConnectionInfo":{"PodmanSocket":{"Path":"/s"}}}]"#,
            r#"[{"ConnectionInfo":{"PodmanSocket":{"Path":"rel.sock"}},"Mounts":[]}]"#,
            r#"[{"ConnectionInfo":{"PodmanSocket":{"Path":""}},"Mounts":[]}]"#,
            r#"[{"ConnectionInfo":{"PodmanSocket":{"Path":"/s"}},"Mounts":[{"Source":"rel"}]}]"#,
            r#"[{"ConnectionInfo":{"PodmanSocket":{"Path":"/s"}},"Mounts":[{"Source":""}]}]"#,
        ] {
            let e = refused(&with_inspect(bad));
            assert!(e.contains("Podman machine could not be read"), "{bad}: {e}");
        }
    }

    #[test]
    fn a_machine_that_shares_nothing_is_read_with_an_empty_list() {
        let m = machine(&with_inspect(
            r#"[{"ConnectionInfo":{"PodmanSocket":{"Path":"/s"}},"Mounts":[]}]"#,
        ))
        .unwrap();
        assert!(m.shared.is_empty());
    }

    fn m(shared: &[&str]) -> Machine {
        Machine {
            name: "envctl".into(),
            socket: "/s".into(),
            shared: shared.iter().map(PathBuf::from).collect(),
        }
    }

    #[test]
    fn a_path_is_shared_when_it_is_a_shared_folder_or_inside_one() {
        let m = m(&["/Users/a/Projects", "/Users/a/.local/state/"]);
        assert!(m.shares(Path::new("/Users/a/Projects")));
        assert!(m.shares(Path::new("/Users/a/Projects/x/y")));
        assert!(m.shares(Path::new("/Users/a/.local/state/envctl")));
        assert!(!m.shares(Path::new("/Users/a/Projects2")));
        assert!(!m.shares(Path::new("/Users/a")));
        assert!(!m.shares(Path::new("/Users/a/Projects/../Other")));
        assert!(!m.shares(Path::new("relative/Projects")));
        assert!(!self::m(&[]).shares(Path::new("/x")));
    }

    #[test]
    fn the_shared_folders_are_listed_for_a_message() {
        assert_eq!(m(&["/a", "/b"]).shared_list(), "/a, /b");
        assert_eq!(m(&[]).shared_list(), "none");
    }

    #[test]
    fn a_bind_mount_outside_the_shared_folders_is_refused_by_name() {
        // `sample()` binds ~/code, which resolves to /home/a/code.
        let found = unreachable(&m(&["/Users/a"]), &sample(), Path::new("/Users/a/.state"));
        assert_eq!(found.len(), 1, "{found:?}");
        let msg = found[0].1.to_string();
        assert!(msg.contains("~/code") && msg.contains("/work"), "{msg}");
        assert!(
            msg.contains("/home/a/code") && msg.contains("/Users/a"),
            "{msg}"
        );
    }

    #[test]
    fn a_state_folder_outside_the_shared_folders_is_refused() {
        let found = unreachable(&m(&["/home/a"]), &sample(), Path::new("/elsewhere/state"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].0.contains("state"), "{}", found[0].0);
        let msg = found[0].1.to_string();
        assert!(
            msg.contains("state folder") && msg.contains("/elsewhere/state"),
            "{msg}"
        );
        assert!(msg.contains("/home/a"), "{msg}");
    }

    #[test]
    fn everything_inside_the_shared_folders_passes_and_hidden_and_redacted_are_not_checked() {
        // The sample's hidden and redacted hosts are in /home/a/code too, so
        // share only the state folder and the code folder.
        let found = unreachable(
            &m(&["/home/a/code", "/home/a/.local/state"]),
            &sample(),
            Path::new("/home/a/.local/state/envctl"),
        );
        assert!(found.is_empty(), "{found:?}");
        // A hidden mount whose host is outside is not checked.
        let mut d = sample();
        d.workspace.mounts = vec![DMount::Hidden {
            at: "/h".into(),
            host: "/nowhere/h".into(),
            kind: crate::desired::KindName::Directory,
        }];
        let found = unreachable(&m(&["/s"]), &d, Path::new("/s/state"));
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn an_empty_shared_list_says_none() {
        let found = unreachable(&m(&[]), &sample(), Path::new("/s"));
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|f| f.1.to_string().contains("(none)")));
    }
}

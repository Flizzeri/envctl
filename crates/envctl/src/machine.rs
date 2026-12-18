//! On macOS, containers run in Podman's virtual machine. What envctl needs
//! from it: the host-side API socket and the shared folders. Read with
//! `podman machine inspect`, which changes nothing. See "On macOS: the
//! Podman machine" in `docs/engine.md`.

use crate::desired::{DMount, Desired};
use crate::engine::{ASK_LIMIT, EngineError, Runner, ask_podman};
use envctl_config::{FileKind, HostFs};
use serde::Deserialize;
use std::io::Read;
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

/// What is read of `podman machine inspect`. Podman's output has more, which
/// is ignored. It does not list the shared folders.
#[derive(Deserialize)]
struct Inspect {
    #[serde(rename = "ConfigDir")]
    config_dir: ConfigDir,
    #[serde(rename = "ConnectionInfo")]
    connection: ConnectionInfo,
    #[serde(rename = "Name")]
    name: String,
}

#[derive(Deserialize)]
struct ConfigDir {
    #[serde(rename = "Path")]
    path: PathBuf,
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

/// What is read of the machine's own configuration file: only the shared
/// folders.
#[derive(Deserialize)]
struct MachineConfig {
    #[serde(rename = "Mounts")]
    mounts: Vec<MountInfo>,
}

#[derive(Deserialize)]
struct MountInfo {
    #[serde(rename = "Source")]
    source: PathBuf,
}

/// The most of the configuration file that is read.
const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

/// The shared folders, from `<ConfigDir.Path>/<Name>.json`.
fn shared_folders(file: &Path, fs: &dyn HostFs) -> Result<Vec<PathBuf>, EngineError> {
    let bad = |why: String| EngineError::Machine(format!("`{}` {why}", file.display()));
    match fs.symlink_metadata(file) {
        Ok(m) if m.kind == FileKind::File => {}
        Ok(m) if m.kind == FileKind::Symlink => {
            return Err(bad("is a symbolic link".into()));
        }
        Ok(_) => return Err(bad("is not a regular file".into())),
        Err(e) => return Err(bad(format!("cannot be read: {e}"))),
    }
    let mut bytes = Vec::new();
    std::fs::File::open(file)
        .and_then(|f| f.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| bad(format!("cannot be read: {e}")))?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(bad(format!("is larger than {MAX_CONFIG_BYTES} bytes")));
    }
    let config: MachineConfig = serde_json::from_slice(&bytes).map_err(|e| {
        bad(format!(
            "is not a machine configuration with a `Mounts` list ({e})"
        ))
    })?;
    let mut shared = Vec::new();
    for m in config.mounts {
        if !m.source.is_absolute() {
            return Err(bad(format!(
                "has a `Mounts[].Source` that is not an absolute path: `{}`",
                m.source.display()
            )));
        }
        shared.push(m.source);
    }
    Ok(shared)
}

/// Read the default connection's machine: the socket from `machine inspect`,
/// the shared folders from the machine's configuration file. Only `system
/// connection list` and `machine inspect` are run; nothing is changed.
pub fn machine(runner: &dyn Runner, fs: &dyn HostFs) -> Result<Machine, EngineError> {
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
    if !inspected.config_dir.path.is_absolute() {
        return Err(bad(
            "`ConfigDir.Path`",
            format!(
                "`{}` is not an absolute path",
                inspected.config_dir.path.display()
            ),
        ));
    }
    if inspected.name.is_empty() || inspected.name.contains('/') {
        return Err(bad(
            "`Name`",
            format!("`{}` is not a machine name", inspected.name),
        ));
    }
    let file = inspected
        .config_dir
        .path
        .join(format!("{}.json", inspected.name));
    let shared = shared_folders(&file, fs)?;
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
    use envctl_config::StdFs;

    const CONNECTIONS: &str = r#"[
    {"Name":"envctl","URI":"ssh://core@127.0.0.1:49657/run/user/503/podman/podman.sock","Identity":"/Users/a/.local/share/containers/podman/machine/machine","IsMachine":true,"Default":true,"ReadWrite":true},
    {"Name":"envctl-root","URI":"ssh://root@127.0.0.1:49657/run/podman/podman.sock","Identity":"/Users/a/.local/share/containers/podman/machine/machine","IsMachine":true,"Default":false,"ReadWrite":true}
]"#;

    /// `podman machine inspect`, as Podman 5.8 prints it (a real run, the
    /// user's paths replaced). It has no `Mounts`.
    fn inspect(config_dir: &str, name: &str) -> String {
        format!(
            r#"[
 {{
  "ConfigDir": {{"Path": "{config_dir}"}},
  "ConnectionInfo": {{
   "PodmanSocket": {{"Path": "/var/folders/xy/T/podman/envctl-api.sock"}},
   "PodmanPipe": null
  }},
  "Created": "2026-12-14T13:24:31.090932+01:00",
  "LastUp": "0001-01-01T00:00:00Z",
  "Name": "{name}",
  "Resources": {{"CPUs": 6, "DiskSize": 100, "Memory": 2048, "USBs": []}},
  "SSHConfig": {{"IdentityPath": "/Users/a/.local/share/containers/podman/machine/machine", "Port": 49657, "RemoteUsername": "core"}},
  "State": "running",
  "UserModeNetworking": true,
  "Rootful": false,
  "Rosetta": false
 }}
]"#
        )
    }

    /// The machine's own configuration file, trimmed to its shape.
    fn config(sources: &[&str]) -> String {
        let mounts: Vec<String> = sources
            .iter()
            .map(|s| {
                format!(
                    r#"{{"OriginalInput":"","ReadOnly":false,"Source":"{s}","Tag":"14a7","Target":"{s}","Type":"virtiofs","VSockNumber":null}}"#
                )
            })
            .collect();
        format!(
            r#"{{"Created":"2026-12-14T13:24:31+01:00","HostUser":{{"Rootful":false,"UID":503}},"LastUp":"0001-01-01T00:00:00Z","Mounts":[{}],"Name":"envctl","Resources":{{"CPUs":6}},"Rosetta":false,"SSH":{{"Port":49657}},"Starting":false,"Swap":0,"Version":1}}"#,
            mounts.join(",")
        )
    }

    const LIST: &[&str] = &["system", "connection", "list", "--format", "json"];

    /// A folder with `envctl.json` in it, as the machine's config folder.
    struct Cfg {
        dir: tempfile::TempDir,
    }

    impl Cfg {
        fn with(text: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("envctl.json"), text).unwrap();
            Self { dir }
        }

        fn path(&self) -> String {
            self.dir.path().display().to_string()
        }

        fn script(&self) -> Script {
            Script::new().on(LIST, Reply::Says(CONNECTIONS.into())).on(
                &["machine", "inspect", "envctl"],
                Reply::Says(inspect(&self.path(), "envctl")),
            )
        }
    }

    fn script_with_inspect(text: &str) -> Script {
        Script::new()
            .on(LIST, Reply::Says(CONNECTIONS.into()))
            .on(&["machine", "inspect", "envctl"], Reply::Says(text.into()))
    }

    fn read(s: &Script) -> Result<Machine, EngineError> {
        machine(s, &StdFs)
    }

    fn refused(s: &Script) -> String {
        read(s).unwrap_err().to_string()
    }

    #[test]
    fn it_reads_the_socket_from_inspect_and_the_folders_from_the_config_file() {
        let c = Cfg::with(&config(&["/Users/a/Projects", "/Users/a/.local/state"]));
        let m = read(&c.script()).unwrap();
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
        let c = Cfg::with(&config(&["/a"]));
        let s = c.script();
        read(&s).unwrap();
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
        let c = Cfg::with(&config(&["/a"]));
        std::fs::rename(
            c.dir.path().join("envctl.json"),
            c.dir.path().join("b.json"),
        )
        .unwrap();
        let list = r#"[
          {"Name":"a","URI":"ssh://x","IsMachine":true,"Default":false},
          {"Name":"b","URI":"ssh://x","IsMachine":true,"Default":true}]"#;
        let s = Script::new().on(LIST, Reply::Says(list.into())).on(
            &["machine", "inspect", "b"],
            Reply::Says(inspect(&c.path(), "b")),
        );
        assert!(read(&s).is_ok());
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
        assert!(read(&s).is_err());
    }

    #[test]
    fn an_inspect_that_lacks_what_is_needed_is_refused() {
        let c = Cfg::with(&config(&["/a"]));
        let good = inspect(&c.path(), "envctl");
        let relative_dir = inspect("rel/dir", "envctl");
        let no_name = inspect(&c.path(), "");
        let slash_name = inspect(&c.path(), "a/b");
        let up_name = inspect(&c.path(), "../x");
        for bad in [
            "",
            "[]",
            "{}",
            "[{}]",
            r#"[{"Name":"envctl","ConfigDir":{"Path":"/d"}}]"#,
            r#"[{"Name":"envctl","ConnectionInfo":{"PodmanSocket":{"Path":"/s"}}}]"#,
            r#"[{"ConfigDir":{"Path":"/d"},"ConnectionInfo":{"PodmanSocket":{"Path":"/s"}}}]"#,
            &good.replace("/var/folders/xy/T/podman/envctl-api.sock", "rel.sock"),
            &good.replace("/var/folders/xy/T/podman/envctl-api.sock", ""),
            &relative_dir,
            &no_name,
            &slash_name,
            &up_name,
        ] {
            let e = refused(&script_with_inspect(bad));
            assert!(e.contains("Podman machine could not be read"), "{bad}: {e}");
        }
    }

    /// The machine's config file is refused, naming the file.
    fn config_refused(text: Option<&str>, why: &str) {
        let c = Cfg::with("{}");
        let file = c.dir.path().join("envctl.json");
        std::fs::remove_file(&file).unwrap();
        if let Some(t) = text {
            std::fs::write(&file, t).unwrap();
        }
        let e = refused(&c.script());
        assert!(e.contains("Podman machine could not be read"), "{why}: {e}");
        assert!(e.contains(&file.display().to_string()), "{why}: {e}");
    }

    #[test]
    fn a_missing_or_invalid_config_file_is_refused_naming_the_file() {
        config_refused(None, "missing");
        config_refused(Some("not json"), "invalid");
        config_refused(Some(""), "empty");
        config_refused(Some("[]"), "not an object");
        config_refused(Some(r#"{"Name":"envctl"}"#), "no Mounts");
        config_refused(Some(r#"{"Mounts":null}"#), "Mounts null");
        config_refused(Some(r#"{"Mounts":{"Source":"/a"}}"#), "Mounts not a list");
        config_refused(Some(r#"{"Mounts":[{"Target":"/a"}]}"#), "no Source");
        config_refused(Some(r#"{"Mounts":[{"Source":"rel"}]}"#), "relative Source");
        config_refused(Some(r#"{"Mounts":[{"Source":""}]}"#), "empty Source");
    }

    #[test]
    fn a_config_file_that_is_a_symlink_a_folder_or_too_big_is_refused() {
        let c = Cfg::with(&config(&["/a"]));
        let file = c.dir.path().join("envctl.json");
        let real = c.dir.path().join("real.json");
        std::fs::rename(&file, &real).unwrap();
        std::os::unix::fs::symlink(&real, &file).unwrap();
        let e = refused(&c.script());
        assert!(
            e.contains("symbolic link") && e.contains("envctl.json"),
            "{e}"
        );

        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        let e = refused(&c.script());
        assert!(e.contains("not a regular file"), "{e}");

        std::fs::remove_dir(&file).unwrap();
        let big = format!(r#"{{"Mounts":[],"Pad":"{}"}}"#, "x".repeat(4 * 1024 * 1024));
        std::fs::write(&file, big).unwrap();
        let e = refused(&c.script());
        assert!(
            e.contains("larger than") && e.contains("envctl.json"),
            "{e}"
        );
    }

    #[test]
    fn a_machine_that_shares_nothing_is_read_with_an_empty_list() {
        let c = Cfg::with(&config(&[]));
        assert!(read(&c.script()).unwrap().shared.is_empty());
    }

    #[test]
    fn nothing_else_in_the_config_file_is_read() {
        let c = Cfg::with(r#"{"Mounts":[{"Source":"/a"}],"Surprise":{"x":[1]}}"#);
        assert_eq!(read(&c.script()).unwrap().shared, [Path::new("/a")]);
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

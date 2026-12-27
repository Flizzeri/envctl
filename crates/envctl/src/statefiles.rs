//! The files `apply` writes in an environment's state folder for the
//! containers to use: the proxy's allow-list, the hidden notes and redacted
//! copies, the empty folder for a project without `.claude`, and the pinned
//! host key. See "The proxy", "The workspace" and "SSH" in `docs/engine.md`
//! and "When they are made" in `docs/redaction.md`.

use crate::commands::ProjectClaude;
use crate::desired::{AccessName, DMount, Desired, KindName};
use crate::hostwrite::{HostError, ensure_dir, write_atomic};
use crate::redacted::{MAX_BYTES, read_capped};
use envctl_config::{EnvVarName, HIDDEN_NOTE, redact};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The allow-list file's text: `allow = [...]`, one rule to a line.
pub fn policy_text(allow: &[String]) -> String {
    if allow.is_empty() {
        return "allow = []\n".into();
    }
    let mut text = String::from("allow = [\n");
    for rule in allow {
        // A JSON string is a TOML basic string.
        let quoted = serde_json::to_string(rule).unwrap_or_default();
        text.push_str(&format!("  {quoted},\n"));
    }
    text.push_str("]\n");
    text
}

/// Write `<env_dir>/egress/policy.toml` (mode 0644, in a folder of 0755),
/// atomically, and return its path.
pub fn write_policy(env_dir: &Path, allow: &[String]) -> Result<PathBuf, HostError> {
    let dir = env_dir.join("egress");
    ensure_dir(&dir, 0o755)?;
    let path = dir.join("policy.toml");
    write_atomic(&path, policy_text(allow).as_bytes(), 0o644)?;
    Ok(path)
}

/// Write the three files for the inside of the workspace to
/// `<env_dir>/workspace/` (files 0644, in a folder of 0755), atomically, and
/// return the folder.
pub fn write_workspace_files(env_dir: &Path, desired: &Desired) -> Result<PathBuf, HostError> {
    use crate::workspacefiles::{
        INSTRUCTIONS_FILE, SSHD_FILE, WORKSPACE_JSON_FILE, managed_instructions, sshd_config,
        workspace_json,
    };
    let dir = env_dir.join("workspace");
    ensure_dir(&dir, 0o755)?;
    let files = [
        (SSHD_FILE, sshd_config(desired.ssh.kex.kex())),
        (INSTRUCTIONS_FILE, managed_instructions(desired)),
        (WORKSPACE_JSON_FILE, workspace_json(desired)),
    ];
    for (name, text) in files {
        write_atomic(&dir.join(name), text.as_bytes(), 0o644)?;
    }
    Ok(dir)
}

/// Where each hidden note and redacted copy is, by the mount's `at`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sources {
    pub hidden: BTreeMap<String, PathBuf>,
    pub redacted: BTreeMap<String, PathBuf>,
}

fn refused(path: &Path, why: impl Into<String>) -> HostError {
    HostError::Refused {
        path: path.to_path_buf(),
        why: why.into(),
    }
}

/// Remove what is at `path`, if anything, unless `keep` says it is the
/// right thing already.
fn clear(path: &Path, keep: impl Fn(&std::fs::Metadata) -> bool) -> Result<(), HostError> {
    let io = |source| HostError::Io {
        action: "remove",
        path: path.to_path_buf(),
        source,
    };
    match std::fs::symlink_metadata(path) {
        Ok(m) if keep(&m) => Ok(()),
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path).map_err(io),
        Ok(_) => std::fs::remove_file(path).map_err(io),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io(e)),
    }
}

/// Remove what is in `dir` but is not one of `wanted`: the note or copy of
/// a mount that is gone.
fn prune(dir: &Path, wanted: &[String]) -> Result<(), HostError> {
    let io = |source| HostError::Io {
        action: "list",
        path: dir.to_path_buf(),
        source,
    };
    for entry in std::fs::read_dir(dir).map_err(io)? {
        let entry = entry.map_err(io)?;
        if !wanted.iter().any(|w| entry.file_name() == w.as_str()) {
            clear(&entry.path(), |_| false)?;
        }
    }
    Ok(())
}

/// Write the note of each hidden mount and the redacted copy of each
/// redacted mount, under `<env_dir>/notes/<i>` and `<env_dir>/redacted/<i>`,
/// where `i` is the mount's position.
pub fn write_notes(env_dir: &Path, mounts: &[DMount]) -> Result<Sources, HostError> {
    let (notes, copies) = (env_dir.join("notes"), env_dir.join("redacted"));
    ensure_dir(&notes, 0o755)?;
    ensure_dir(&copies, 0o755)?;
    let mut sources = Sources::default();
    let (mut kept_notes, mut kept_copies) = (Vec::new(), Vec::new());
    for (i, mount) in mounts.iter().enumerate() {
        match mount {
            DMount::Hidden { at, kind, .. } => {
                let path = notes.join(i.to_string());
                match kind {
                    KindName::Directory => {
                        clear(&path, std::fs::Metadata::is_dir)?;
                        ensure_dir(&path, 0o755)?;
                        let note = path.join("NOTE.md");
                        write_atomic(&note, HIDDEN_NOTE.as_bytes(), 0o644)?;
                    }
                    KindName::File => {
                        clear(&path, std::fs::Metadata::is_file)?;
                        write_atomic(&path, HIDDEN_NOTE.as_bytes(), 0o644)?;
                    }
                }
                kept_notes.push(i.to_string());
                sources.hidden.insert(at.clone(), path);
            }
            DMount::Redacted { at, host, show } => {
                let path = copies.join(i.to_string());
                let copy = redacted_copy(at, host, show)?;
                clear(&path, std::fs::Metadata::is_file)?;
                write_atomic(&path, copy.as_bytes(), 0o644)?;
                kept_copies.push(i.to_string());
                sources.redacted.insert(at.clone(), path);
            }
            DMount::Bind { .. } | DMount::Volume { .. } => {}
        }
    }
    prune(&notes, &kept_notes)?;
    prune(&copies, &kept_copies)?;
    Ok(sources)
}

/// The host file of a redacted mount, redacted. A file that cannot be read
/// with certainty is refused, with its line number and never its content.
fn redacted_copy(at: &str, host: &str, show: &[String]) -> Result<String, HostError> {
    let path = Path::new(host);
    let why = |e: &dyn std::fmt::Display| {
        refused(
            path,
            format!("cannot be redacted for the mount at `{at}`: {e}"),
        )
    };
    let show = show
        .iter()
        .map(|s| EnvVarName::new(s))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| why(&e))?;
    let bytes = read_capped(path, MAX_BYTES).map_err(|e| why(&e))?;
    redact(&bytes, &show).map_err(|e| why(&e))
}

/// What goes at `<folder>/.claude` for each `rw` folder mount, by its `at`.
/// The folder's own, or else `<env_dir>/empty`, made here.
pub fn project_claude(
    env_dir: &Path,
    mounts: &[DMount],
) -> Result<BTreeMap<String, ProjectClaude>, HostError> {
    let mut found = BTreeMap::new();
    for mount in mounts {
        let DMount::Bind {
            at,
            access: AccessName::Rw,
            resolved,
            kind: KindName::Directory,
            ..
        } = mount
        else {
            continue;
        };
        let own = Path::new(resolved).join(".claude");
        let state = match std::fs::symlink_metadata(&own) {
            // The agent can write in this folder: a link would bring any
            // folder of the user's in, read-only, as the project settings.
            Ok(m) if m.file_type().is_symlink() => {
                return Err(refused(
                    &own,
                    "is a symbolic link; refused, because the agent can write there and a link would show it any folder as the project's settings",
                ));
            }
            Ok(m) if m.is_dir() => ProjectClaude::Own,
            Ok(_) => return Err(refused(&own, "is not a folder; refused")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let empty = env_dir.join("empty");
                ensure_dir(&empty, 0o755)?;
                ProjectClaude::Empty(empty)
            }
            Err(source) => {
                return Err(HostError::Io {
                    action: "inspect",
                    path: own,
                    source,
                });
            }
        };
        found.insert(at.clone(), state);
    }
    Ok(found)
}

/// How every `ssh-ed25519` public key starts, in base64: the length-prefixed
/// text `ssh-ed25519`.
const ED25519_KEY_PREFIX: &str = "AAAAC3NzaC1lZDI1NTE5";

/// The `known_hosts` line that pins the host key `public` (the text of
/// `ssh_host_ed25519_key.pub`) under the alias `envctl-<name>`.
pub fn known_hosts(name: &str, public: &str) -> Result<String, HostError> {
    let path = Path::new("ssh_host_ed25519_key.pub");
    let mut lines = public.lines();
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return Err(refused(path, "is not a single public key line"));
    };
    let mut fields = line.split_whitespace();
    match (fields.next(), fields.next()) {
        (Some("ssh-ed25519"), Some(key))
            if key.starts_with(ED25519_KEY_PREFIX)
                && key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')) =>
        {
            Ok(format!("envctl-{name} ssh-ed25519 {key}\n"))
        }
        _ => Err(refused(
            path,
            "is not an `ssh-ed25519` public key; refused, because the host key cannot be pinned",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desired::{AccessName, KindName};
    use std::os::unix::fs::{MetadataExt, symlink};

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().mode() & 0o7777
    }

    fn env_dir() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("proj");
        std::fs::create_dir(&d).unwrap();
        (t, d)
    }

    fn rw(at: &str, resolved: &Path, kind: KindName) -> DMount {
        DMount::Bind {
            at: at.into(),
            access: AccessName::Rw,
            host: "~/x".into(),
            resolved: resolved.display().to_string(),
            kind,
            sensitive: false,
            credentials: vec![],
        }
    }

    #[test]
    fn the_policy_lists_every_rule_in_order_and_an_empty_list_is_valid() {
        let rules = ["b.example.com".to_owned(), "*.a.example.com".to_owned()];
        assert_eq!(
            policy_text(&rules),
            "allow = [\n  \"b.example.com\",\n  \"*.a.example.com\",\n]\n"
        );
        assert_eq!(policy_text(&[]), "allow = []\n");
        // A rule is written as a string, whatever it holds.
        assert_eq!(
            policy_text(&["a\"b\\c".to_owned()]),
            "allow = [\n  \"a\\\"b\\\\c\",\n]\n"
        );
    }

    #[test]
    fn the_policy_file_is_0644_in_a_0755_folder_and_replaced_atomically() {
        let (_t, d) = env_dir();
        let path = write_policy(&d, &["a.example.com".into()]).unwrap();
        assert_eq!(path, d.join("egress/policy.toml"));
        assert_eq!(mode(&path), 0o644);
        assert_eq!(mode(&d.join("egress")), 0o755);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "allow = [\n  \"a.example.com\",\n]\n"
        );
        let first = std::fs::metadata(&path).unwrap().ino();
        write_policy(&d, &[]).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "allow = []\n");
        assert_ne!(std::fs::metadata(&path).unwrap().ino(), first);
        let names: Vec<_> = std::fs::read_dir(d.join("egress"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["policy.toml"]);
    }

    #[test]
    fn a_hidden_folder_is_a_folder_holding_the_note_and_a_hidden_file_is_the_note() {
        let (_t, d) = env_dir();
        let mounts = [
            DMount::Volume { at: "/v".into() },
            DMount::Hidden {
                at: "/work/secrets".into(),
                host: "/h/secrets".into(),
                kind: KindName::Directory,
            },
            DMount::Hidden {
                at: "/work/key".into(),
                host: "/h/key".into(),
                kind: KindName::File,
            },
        ];
        let s = write_notes(&d, &mounts).unwrap();
        let note = envctl_config::HIDDEN_NOTE;
        assert_eq!(s.hidden["/work/secrets"], d.join("notes/1"));
        assert_eq!(s.hidden["/work/key"], d.join("notes/2"));
        assert!(s.redacted.is_empty());
        let folder = d.join("notes/1");
        assert!(folder.is_dir());
        assert_eq!(mode(&folder), 0o755);
        assert_eq!(
            std::fs::read_to_string(folder.join("NOTE.md")).unwrap(),
            note
        );
        assert_eq!(mode(&folder.join("NOTE.md")), 0o644);
        let file = d.join("notes/2");
        assert!(file.is_file());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), note);
        assert_eq!(mode(&file), 0o644);
        assert_eq!(mode(&d.join("notes")), 0o755);
        // The note names nothing from the host.
        assert!(!note.contains("/h/"));
    }

    #[test]
    fn a_redacted_copy_is_made_from_the_host_file_as_it_is_now() {
        let (t, d) = env_dir();
        let env = t.path().join("dot.env");
        std::fs::write(&env, "# old: PORT=1\nPORT=8080\nexport SECRET=hunter2\n").unwrap();
        let mounts = [
            DMount::Volume { at: "/v".into() },
            DMount::Redacted {
                at: "/work/.env".into(),
                host: env.display().to_string(),
                show: vec!["PORT".into()],
            },
        ];
        let s = write_notes(&d, &mounts).unwrap();
        let copy = d.join("redacted/1");
        assert_eq!(s.redacted["/work/.env"], copy);
        assert_eq!(
            std::fs::read_to_string(&copy).unwrap(),
            "\nPORT=8080\nexport SECRET=REDACTED\n"
        );
        assert_eq!(mode(&copy), 0o644);
        assert_eq!(mode(&d.join("redacted")), 0o755);
        // Rewritten when the host file changes.
        std::fs::write(&env, "PORT=9\nOTHER=y\n").unwrap();
        write_notes(&d, &mounts).unwrap();
        assert_eq!(
            std::fs::read_to_string(&copy).unwrap(),
            "PORT=9\nOTHER=REDACTED\n"
        );
    }

    #[test]
    fn a_redacted_file_that_cannot_be_read_with_certainty_is_refused_without_a_copy() {
        let (t, d) = env_dir();
        let env = t.path().join("dot.env");
        std::fs::write(&env, "this is not a dotenv line\n").unwrap();
        let mounts = [DMount::Redacted {
            at: "/work/.env".into(),
            host: env.display().to_string(),
            show: vec![],
        }];
        let e = write_notes(&d, &mounts).unwrap_err();
        let text = e.to_string();
        assert!(
            text.contains("/work/.env") || text.contains("dot.env"),
            "{text}"
        );
        assert!(text.contains("line 1"), "{text}");
        assert!(
            !text.contains("this is not"),
            "never quotes the line: {text}"
        );
        assert!(!d.join("redacted/0").exists());
        // A link in place of the file is refused too.
        std::fs::remove_file(&env).unwrap();
        std::fs::write(t.path().join("real"), "A=1\n").unwrap();
        symlink(t.path().join("real"), &env).unwrap();
        assert!(write_notes(&d, &mounts).is_err());
    }

    #[test]
    fn the_copy_of_an_earlier_kind_is_replaced_and_stale_entries_are_removed() {
        let (_t, d) = env_dir();
        // `notes/0` was a file; the mount there is a folder now.
        std::fs::create_dir(d.join("notes")).unwrap();
        std::fs::write(d.join("notes/0"), "old").unwrap();
        // `notes/9` belongs to a mount that is gone.
        std::fs::create_dir(d.join("notes/9")).unwrap();
        std::fs::write(d.join("notes/9/NOTE.md"), "old").unwrap();
        let mounts = [DMount::Hidden {
            at: "/x".into(),
            host: "/h/x".into(),
            kind: KindName::Directory,
        }];
        write_notes(&d, &mounts).unwrap();
        assert!(d.join("notes/0").is_dir());
        assert!(d.join("notes/0/NOTE.md").is_file());
        assert!(!d.join("notes/9").exists());
    }

    #[test]
    fn a_folder_mounted_rw_keeps_its_own_claude_folder_or_gets_the_empty_one() {
        let (t, d) = env_dir();
        let with = t.path().join("with");
        let without = t.path().join("without");
        for p in [&with, &without] {
            std::fs::create_dir(p).unwrap();
        }
        std::fs::create_dir(with.join(".claude")).unwrap();
        let file = t.path().join("file");
        std::fs::write(&file, "").unwrap();
        let mounts = [
            rw("/a", &with, KindName::Directory),
            rw("/b", &without, KindName::Directory),
            // Not a folder, and not rw: neither gets a `.claude`.
            rw("/f", &file, KindName::File),
            DMount::Bind {
                at: "/ro".into(),
                access: AccessName::Ro,
                host: "~/x".into(),
                resolved: without.display().to_string(),
                kind: KindName::Directory,
                sensitive: false,
                credentials: vec![],
            },
        ];
        let got = project_claude(&d, &mounts).unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got["/a"], ProjectClaude::Own);
        assert_eq!(got["/b"], ProjectClaude::Empty(d.join("empty")));
        assert!(d.join("empty").is_dir());
        assert_eq!(mode(&d.join("empty")), 0o755);
        assert_eq!(std::fs::read_dir(d.join("empty")).unwrap().count(), 0);
    }

    #[test]
    fn nothing_is_made_when_every_folder_has_its_own_claude_folder() {
        let (t, d) = env_dir();
        let with = t.path().join("with");
        std::fs::create_dir_all(with.join(".claude")).unwrap();
        project_claude(&d, &[rw("/a", &with, KindName::Directory)]).unwrap();
        assert!(!d.join("empty").exists());
    }

    #[test]
    fn a_claude_entry_that_is_a_link_or_a_file_is_refused() {
        let (t, d) = env_dir();
        let project = t.path().join("p");
        std::fs::create_dir_all(&project).unwrap();
        let mounts = [rw("/a", &project, KindName::Directory)];
        // The agent can write here: a link could bring any folder in.
        symlink(t.path(), project.join(".claude")).unwrap();
        let e = project_claude(&d, &mounts).unwrap_err();
        assert!(e.to_string().contains("symbolic link"), "{e}");
        std::fs::remove_file(project.join(".claude")).unwrap();
        std::fs::write(project.join(".claude"), "x").unwrap();
        let e = project_claude(&d, &mounts).unwrap_err();
        assert!(e.to_string().contains(".claude"), "{e}");
    }

    #[test]
    fn the_three_workspace_files_are_0644_in_a_0755_folder_and_replaced_atomically() {
        let (_t, d) = env_dir();
        let desired = crate::testutil::sample();
        let dir = write_workspace_files(&d, &desired).unwrap();
        assert_eq!(dir, d.join("workspace"));
        assert_eq!(mode(&dir), 0o755);
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
        assert_eq!(
            read("sshd.conf"),
            crate::workspacefiles::sshd_config(desired.ssh.kex.kex())
        );
        assert_eq!(
            read("CLAUDE.md"),
            crate::workspacefiles::managed_instructions(&desired)
        );
        assert_eq!(
            read("workspace.json"),
            crate::workspacefiles::workspace_json(&desired)
        );
        for f in ["sshd.conf", "CLAUDE.md", "workspace.json"] {
            assert_eq!(mode(&dir.join(f)), 0o644, "{f}");
        }
        // Rewritten with a new inode, and nothing is left beside them.
        let first = std::fs::metadata(dir.join("sshd.conf")).unwrap().ino();
        write_workspace_files(&d, &desired).unwrap();
        assert_ne!(
            std::fs::metadata(dir.join("sshd.conf")).unwrap().ino(),
            first
        );
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["CLAUDE.md", "sshd.conf", "workspace.json"]);
    }

    #[test]
    fn a_link_in_place_of_the_workspace_folder_is_refused() {
        let (t, d) = env_dir();
        symlink(t.path(), d.join("workspace")).unwrap();
        let e = write_workspace_files(&d, &crate::testutil::sample()).unwrap_err();
        assert!(e.to_string().contains("symbolic link"), "{e}");
        assert!(!t.path().join("sshd.conf").exists());
    }

    #[test]
    fn known_hosts_pins_the_host_key_under_the_alias() {
        assert_eq!(
            known_hosts(
                "proj",
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIabc+/= envctl-proj-host\n"
            )
            .unwrap(),
            "envctl-proj ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIabc+/=\n"
        );
    }

    #[test]
    fn a_public_key_that_is_not_an_ed25519_key_line_is_refused() {
        for bad in [
            "",
            "ssh-ed25519\n",
            "ssh-rsa AAAAB3Nza envctl\n",
            "ssh-ed25519 not base64!\n",
            "ssh-ed25519 AAAA\nssh-ed25519 BBBB\n",
            "ssh-ed25519 AAAA\u{0} x\n",
        ] {
            assert!(known_hosts("proj", bad).is_err(), "{bad:?}");
        }
    }
}

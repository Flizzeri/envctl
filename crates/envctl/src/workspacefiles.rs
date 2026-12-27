//! The three files envctl generates for the inside of the workspace: sshd's
//! settings, the managed instructions and the list of writable mounts. See
//! "Files envctl writes per environment" in `docs/workspace.md`.

use crate::desired::{AccessName, DMount, Desired, KindName};
use crate::sshentry::kex_algorithms;
use envctl_config::Kex;
use serde::Serialize;

/// Where each file is mounted in the workspace.
pub const SSHD_AT: &str = "/etc/ssh/sshd_config.d/00-envctl.conf";
pub const INSTRUCTIONS_AT: &str = "/etc/claude-code/CLAUDE.md";
pub const WORKSPACE_JSON_AT: &str = "/etc/envctl/workspace.json";

/// The files' names in `<state>/<name>/workspace/`.
pub const SSHD_FILE: &str = "sshd.conf";
pub const INSTRUCTIONS_FILE: &str = "CLAUDE.md";
pub const WORKSPACE_JSON_FILE: &str = "workspace.json";

/// sshd's settings, with the environment's kex setting.
pub fn sshd_config(kex: Kex) -> String {
    format!(
        "PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
AllowUsers claude
AuthorizedKeysFile /etc/ssh/authorized_keys/%u
StrictModes yes
UsePAM no
AllowAgentForwarding no
AllowTcpForwarding no
AllowStreamLocalForwarding no
X11Forwarding no
PermitTunnel no
GatewayPorts no
PermitUserEnvironment no
HostKey /etc/ssh/envctl-host-keys/ssh_host_ed25519_key
KexAlgorithms {}
SetEnv HTTPS_PROXY=http://envctl-proxy:3128 HTTP_PROXY=http://envctl-proxy:3128 https_proxy=http://envctl-proxy:3128 http_proxy=http://envctl-proxy:3128 NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1
",
        kex_algorithms(kex)
    )
}

#[derive(Serialize)]
struct WorkspaceJson<'a> {
    schema: u32,
    writable: Vec<&'a str>,
}

/// `{"schema":1,"writable":[...]}`: the `at` of every `rw` bind mount of a
/// folder and of every volume, in mount order.
pub fn workspace_json(desired: &Desired) -> String {
    let writable = desired
        .workspace
        .mounts
        .iter()
        .filter_map(|m| match m {
            DMount::Bind {
                at,
                access: AccessName::Rw,
                kind: KindName::Directory,
                ..
            }
            | DMount::Volume { at } => Some(at.as_str()),
            _ => None,
        })
        .collect();
    serde_json::to_string(&WorkspaceJson {
        schema: 1,
        writable,
    })
    .unwrap_or_default()
}

/// `text` as a Markdown code span, with a fence longer than any run of
/// backticks inside it.
fn code(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

fn access_word(writable: bool) -> &'static str {
    if writable { "writable" } else { "read-only" }
}

/// The managed `CLAUDE.md`: the environment's limits in plain sentences.
/// It names nothing from the host: no resolved path, no state folder.
pub fn managed_instructions(desired: &Desired) -> String {
    let mounts = &desired.workspace.mounts;
    let mut text = String::from(
        "# The limits of this environment\n\nYou are working in a sandbox. Its limits are on purpose and cannot be changed from inside.\n",
    );

    text.push_str("\n## Folders and files\n\n");
    let mut any = false;
    for m in mounts {
        let line = match m {
            DMount::Bind {
                at, access, kind, ..
            } => format!(
                "{} is a {} and is {}.",
                code(at),
                match kind {
                    KindName::Directory => "folder",
                    KindName::File => "file",
                },
                access_word(*access == AccessName::Rw)
            ),
            DMount::Volume { at } => format!(
                "{} is a volume and is writable. What you put there stays between sessions.",
                code(at)
            ),
            DMount::Hidden { .. } | DMount::Redacted { .. } => continue,
        };
        text.push_str(&format!("- {line}\n"));
        any = true;
    }
    if !any {
        text.push_str("Nothing from the user's machine is mounted.\n");
    }

    let hidden: Vec<&str> = mounts
        .iter()
        .filter_map(|m| match m {
            DMount::Hidden { at, .. } => Some(at.as_str()),
            _ => None,
        })
        .collect();
    if !hidden.is_empty() {
        text.push_str("\n## Hidden paths\n\n");
        for at in hidden {
            text.push_str(&format!(
                "- {} is hidden on purpose. It holds only a note, not the real contents.\n",
                code(at)
            ));
        }
    }

    let redacted: Vec<(&str, &[String])> = mounts
        .iter()
        .filter_map(|m| match m {
            DMount::Redacted { at, show, .. } => Some((at.as_str(), show.as_slice())),
            _ => None,
        })
        .collect();
    if !redacted.is_empty() {
        text.push_str("\n## Redacted files\n\n");
        for (at, show) in redacted {
            let shown = if show.is_empty() {
                "no variable's value is shown".to_owned()
            } else {
                let names: Vec<String> = show.iter().map(|s| code(s)).collect();
                format!("only the values of {} are shown", names.join(", "))
            };
            text.push_str(&format!(
                "- {} is redacted: every value is replaced by `REDACTED`, and {shown}.\n",
                code(at)
            ));
        }
    }

    text.push_str(
        "\n## The network\n\nThe network reaches only the allowed hosts, through the proxy. Direct connections and DNS lookups are blocked on purpose.\n\n",
    );
    if desired.proxy.allow.is_empty() {
        text.push_str("No host is allowed.\n");
    } else {
        text.push_str("The allowed hosts, as rules:\n\n");
        for rule in &desired.proxy.allow {
            text.push_str(&format!("- {}\n", code(rule)));
        }
    }

    text.push_str(
        "\n## Git\n\nGit works through Bash. The app's own git features are off on purpose.\n",
    );

    text.push_str(
        "\n## When something is missing\n\nThese limits cannot be changed from inside. When something is missing, such as a file, a secret, a host or a tool, do not search for a way around it: stop and ask the user.\n",
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desired::{AccessName, DMount, KindName};
    use crate::testutil::sample;

    const SSHD_HEAD: &str = "PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
AllowUsers claude
AuthorizedKeysFile /etc/ssh/authorized_keys/%u
StrictModes yes
UsePAM no
AllowAgentForwarding no
AllowTcpForwarding no
AllowStreamLocalForwarding no
X11Forwarding no
PermitTunnel no
GatewayPorts no
PermitUserEnvironment no
HostKey /etc/ssh/envctl-host-keys/ssh_host_ed25519_key
";
    const SSHD_TAIL: &str = "SetEnv HTTPS_PROXY=http://envctl-proxy:3128 HTTP_PROXY=http://envctl-proxy:3128 https_proxy=http://envctl-proxy:3128 http_proxy=http://envctl-proxy:3128 NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1
";

    #[test]
    fn sshd_settings_are_exactly_the_documented_block_for_each_kex_setting() {
        for (kex, line) in [
            (
                Kex::PqOnly,
                "KexAlgorithms mlkem768x25519-sha256,sntrup761x25519-sha512\n",
            ),
            (
                Kex::PqPreferred,
                "KexAlgorithms mlkem768x25519-sha256,sntrup761x25519-sha512,curve25519-sha256,curve25519-sha256@libssh.org\n",
            ),
        ] {
            assert_eq!(sshd_config(kex), format!("{SSHD_HEAD}{line}{SSHD_TAIL}"));
        }
    }

    fn bind(at: &str, access: AccessName, kind: KindName) -> DMount {
        DMount::Bind {
            at: at.into(),
            access,
            host: "~/x".into(),
            resolved: "/h/x".into(),
            kind,
            sensitive: false,
            credentials: vec![],
        }
    }

    #[test]
    fn the_writable_list_holds_rw_folders_and_volumes_in_mount_order() {
        let mut d = sample();
        d.workspace.mounts = vec![
            bind("/a", AccessName::Rw, KindName::Directory),
            bind("/ro", AccessName::Ro, KindName::Directory),
            DMount::Volume { at: "/v".into() },
            // A file is not a folder, and a hidden or redacted mount is not writable.
            bind("/f", AccessName::Rw, KindName::File),
            DMount::Hidden {
                at: "/a/h".into(),
                host: "/h/h".into(),
                kind: KindName::Directory,
            },
            bind("/b", AccessName::Rw, KindName::Directory),
        ];
        assert_eq!(
            workspace_json(&d),
            r#"{"schema":1,"writable":["/a","/v","/b"]}"#
        );
        d.workspace.mounts.clear();
        assert_eq!(workspace_json(&d), r#"{"schema":1,"writable":[]}"#);
    }

    #[test]
    fn the_writable_list_is_valid_json_whatever_the_path() {
        let mut d = sample();
        d.workspace.mounts = vec![DMount::Volume {
            at: "/a\"b\\c".into(),
        }];
        let v: serde_json::Value = serde_json::from_str(&workspace_json(&d)).unwrap();
        assert_eq!(v["writable"][0], "/a\"b\\c");
    }

    /// A desired environment whose host paths all hold `marker`.
    fn marked(marker: &str) -> Desired {
        let mut d = sample();
        d.workspace.mounts = vec![
            DMount::Bind {
                at: "/work".into(),
                access: AccessName::Rw,
                host: format!("~/{marker}/code"),
                resolved: format!("/Users/{marker}/code"),
                kind: KindName::Directory,
                sensitive: false,
                credentials: vec![format!("/Users/{marker}/.ssh")],
            },
            DMount::Hidden {
                at: "/work/secrets".into(),
                host: format!("/Users/{marker}/code/secrets"),
                kind: KindName::Directory,
            },
            DMount::Redacted {
                at: "/work/.env".into(),
                host: format!("/Users/{marker}/code/.env"),
                show: vec!["PORT".into(), "MODE".into()],
            },
            DMount::Volume {
                at: "/work/node_modules".into(),
            },
            DMount::Bind {
                at: "/work/app.conf".into(),
                access: AccessName::Ro,
                host: format!("/Users/{marker}/app.conf"),
                resolved: format!("/Users/{marker}/app.conf"),
                kind: KindName::File,
                sensitive: false,
                credentials: vec![],
            },
        ];
        d.to_create = vec![crate::desired::ToCreate {
            path: format!("/Users/{marker}/code/node_modules"),
            kind: KindName::Directory,
        }];
        d.proxy.allow = vec![
            "registry.npmjs.org".into(),
            "http://plain.example.com".into(),
        ];
        d
    }

    #[test]
    fn the_instructions_name_nothing_from_the_host() {
        let marker = "ZZ-HOST-MARKER-ZZ";
        let text = managed_instructions(&marked(marker));
        assert!(!text.is_empty());
        assert!(!text.contains(marker), "{text}");
        // The container paths are named: the check above is not vacuous.
        assert!(text.contains("/work/secrets"), "{text}");
    }

    #[test]
    fn the_instructions_cover_every_item_of_the_spec() {
        let text = managed_instructions(&marked("m"));
        for want in [
            // folders, with their access
            "`/work` is a folder and is writable",
            "`/work/app.conf` is a file and is read-only",
            "`/work/node_modules` is a volume and is writable",
            // hidden
            "`/work/secrets` is hidden on purpose",
            // redacted, with the shown names
            "`/work/.env` is redacted",
            "`PORT`, `MODE`",
            // allowed hosts, as rules
            "`registry.npmjs.org`",
            "`http://plain.example.com`",
            // the network sentence
            "only the allowed hosts",
            "Direct connections and DNS lookups are blocked on purpose",
            // git
            "Git works through Bash",
            "The app's own git features are off on purpose",
            // the ending
            "cannot be changed from inside",
            "stop and ask the user",
        ] {
            assert!(text.contains(want), "missing `{want}` in:\n{text}");
        }
    }

    #[test]
    fn nothing_hidden_or_redacted_or_allowed_is_said_when_there_is_none() {
        let mut d = sample();
        d.workspace.mounts = vec![bind("/work", AccessName::Rw, KindName::Directory)];
        d.proxy.allow.clear();
        let text = managed_instructions(&d);
        assert!(!text.contains("hidden on purpose"), "{text}");
        assert!(!text.contains("redacted"), "{text}");
        assert!(text.contains("No host is allowed"), "{text}");
    }

    #[test]
    fn a_redacted_file_with_nothing_shown_says_so() {
        let mut d = sample();
        d.workspace.mounts = vec![DMount::Redacted {
            at: "/w/.env".into(),
            host: "/h/.env".into(),
            show: vec![],
        }];
        let text = managed_instructions(&d);
        assert!(text.contains("`/w/.env` is redacted"), "{text}");
        assert!(text.contains("no variable's value is shown"), "{text}");
    }

    #[test]
    fn a_backtick_in_a_path_cannot_end_its_code_span() {
        let mut d = sample();
        d.workspace.mounts = vec![DMount::Volume { at: "/a`b".into() }];
        let text = managed_instructions(&d);
        assert!(text.contains("``/a`b``"), "{text}");
    }
}

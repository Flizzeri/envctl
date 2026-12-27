//! The `Host` entries in `<state>/ssh_config`. See "SSH" in
//! `docs/engine.md`.

use crate::engine::EngineError;
use crate::names;
use envctl_config::Kex;
use std::path::Path;

/// The key exchange algorithms of a setting, as the spike proved them.
pub(crate) fn kex_algorithms(kex: Kex) -> &'static str {
    match kex {
        Kex::PqOnly => "mlkem768x25519-sha256,sntrup761x25519-sha512",
        Kex::PqPreferred => {
            "mlkem768x25519-sha256,sntrup761x25519-sha512,curve25519-sha256,curve25519-sha256@libssh.org"
        }
    }
}

/// An absolute path that can stand in an `ssh_config` line unquoted: no
/// white space, quotes or control characters, which would split the line or
/// start another.
fn written(what: &'static str, path: &Path) -> Result<String, EngineError> {
    if !path.is_absolute() {
        return Err(EngineError::NotAbsolute {
            what,
            path: path.display().to_string(),
        });
    }
    match path.to_str() {
        Some(t)
            if !t
                .chars()
                .any(|c| c.is_whitespace() || c == '"' || c.is_control()) =>
        {
            Ok(t.to_owned())
        }
        _ => Err(EngineError::Unsafe {
            what,
            value: path.display().to_string(),
            why: "it is not UTF-8 text, or holds white space, a quote or a control character, which `ssh_config` would read as something else",
        }),
    }
}

/// The entry for environment `name`. `podman_path` is `podman`'s full path;
/// the desktop app may run `ssh` with a different `PATH`.
pub fn ssh_entry(
    name: &str,
    podman_path: &Path,
    state_dir: &Path,
    kex: Kex,
) -> Result<String, EngineError> {
    let podman = written("the path of podman", podman_path)?;
    let state = written("the state folder", state_dir)?;
    let ws = names::workspace(name);
    let kex = kex_algorithms(kex);
    Ok(format!(
        "Host envctl-{name}
  User claude
  ProxyCommand {podman} exec -i -u root {ws} /usr/local/sbin/envctl-sshd
  IdentityFile {state}/{name}/id_ed25519
  IdentitiesOnly yes
  UserKnownHostsFile {state}/{name}/known_hosts
  HostKeyAlias envctl-{name}
  StrictHostKeyChecking yes
  ForwardAgent no
  ForwardX11 no
  KexAlgorithms {kex}
"
    ))
}

/// The whole file: every entry, sorted by environment name. Nothing else is
/// written to it.
pub fn render_ssh_config(entries: &[(String, String)]) -> String {
    let mut sorted: Vec<&(String, String)> = entries.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let texts: Vec<&str> = sorted.iter().map(|e| e.1.as_str()).collect();
    texts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PQ_ONLY: &str = "mlkem768x25519-sha256,sntrup761x25519-sha512";
    const PQ_PREFERRED: &str = "mlkem768x25519-sha256,sntrup761x25519-sha512,curve25519-sha256,curve25519-sha256@libssh.org";

    fn entry(kex: &str) -> String {
        format!(
            "Host envctl-proj
  User claude
  ProxyCommand /opt/bin/podman exec -i -u root envctl-proj-ws /usr/local/sbin/envctl-sshd
  IdentityFile /st/proj/id_ed25519
  IdentitiesOnly yes
  UserKnownHostsFile /st/proj/known_hosts
  HostKeyAlias envctl-proj
  StrictHostKeyChecking yes
  ForwardAgent no
  ForwardX11 no
  KexAlgorithms {kex}
"
        )
    }

    fn make(kex: Kex) -> Result<String, EngineError> {
        ssh_entry("proj", Path::new("/opt/bin/podman"), Path::new("/st"), kex)
    }

    #[test]
    fn the_entry_is_exactly_the_spec_for_each_kex_setting() {
        assert_eq!(make(Kex::PqOnly).unwrap(), entry(PQ_ONLY));
        assert_eq!(make(Kex::PqPreferred).unwrap(), entry(PQ_PREFERRED));
    }

    #[test]
    fn a_relative_podman_path_is_refused() {
        for p in ["podman", "./podman", "bin/podman", ""] {
            let e = ssh_entry("proj", Path::new(p), Path::new("/st"), Kex::PqOnly).unwrap_err();
            assert!(e.to_string().contains("absolute"), "{p}: {e}");
        }
    }

    #[test]
    fn a_relative_state_folder_is_refused() {
        let e =
            ssh_entry("proj", Path::new("/p/podman"), Path::new("st"), Kex::PqOnly).unwrap_err();
        assert!(e.to_string().contains("absolute"), "{e}");
    }

    #[test]
    fn a_path_that_would_split_or_inject_a_line_is_refused() {
        for bad in ["/a b/podman", "/a\"b/podman", "/a\nHost x/podman", "/a\tb"] {
            let e = ssh_entry("proj", Path::new(bad), Path::new("/st"), Kex::PqOnly).unwrap_err();
            assert!(matches!(e, EngineError::Unsafe { .. }), "{bad:?}: {e}");
            let e =
                ssh_entry("proj", Path::new("/p/podman"), Path::new(bad), Kex::PqOnly).unwrap_err();
            assert!(matches!(e, EngineError::Unsafe { .. }), "{bad:?}: {e}");
        }
    }

    #[test]
    fn the_file_holds_every_entry_sorted_by_name() {
        let entries = vec![
            (
                "zed".to_owned(),
                "Host envctl-zed\n  User claude\n".to_owned(),
            ),
            (
                "abc".to_owned(),
                "Host envctl-abc\n  User claude\n".to_owned(),
            ),
        ];
        assert_eq!(
            render_ssh_config(&entries),
            "Host envctl-abc\n  User claude\n\nHost envctl-zed\n  User claude\n"
        );
        assert_eq!(render_ssh_config(&[]), "");
    }
}

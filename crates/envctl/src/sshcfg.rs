//! The check for the `Include` line in `~/.ssh/config`. It only reads the
//! file; envctl never edits it. See "SSH" in `docs/cli.md`.

use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncludeCheck {
    Present,
    Missing,
    /// The file could not be read; the reason.
    Unknown(String),
}

/// How the state folder's `ssh_config` can be written in an `Include`:
/// with `~/`, when it is under the home folder, or in full.
fn spellings(home: &Path, ssh_config: &Path) -> Vec<String> {
    let mut all = vec![ssh_config.display().to_string()];
    if let Ok(rest) = ssh_config.strip_prefix(home) {
        all.push(format!("~/{}", rest.display()));
    }
    all
}

/// The line to add, exactly.
pub fn include_line(home: &Path, ssh_config: &Path) -> String {
    // `spellings` puts the full path first and the `~/` form, if any, last.
    let best = spellings(home, ssh_config).pop().unwrap_or_default();
    format!("Include {best}")
}

/// Split a line into its keyword and its arguments, as `ssh_config(5)`
/// does: the keyword ends at white space or `=`, arguments are separated by
/// white space, and double quotes group.
fn split_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line
        .find(|c: char| c.is_whitespace() || c == '=')
        .unwrap_or(line.len());
    let (keyword, rest) = line.split_at(end);
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for c in rest.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    Some((keyword.to_ascii_lowercase(), args))
}

/// Whether `text` has an `Include` naming one of `spellings` before the
/// first `Host` or `Match` line (after one, OpenSSH applies an `Include`
/// only inside that block).
fn has_include(text: &str, spellings: &[String]) -> bool {
    for line in text.lines() {
        let Some((keyword, args)) = split_line(line) else {
            continue;
        };
        match keyword.as_str() {
            "host" | "match" => return false,
            "include" if args.iter().any(|a| spellings.contains(a)) => return true,
            _ => {}
        }
    }
    false
}

/// The most of `~/.ssh/config` that is read.
const MAX_BYTES: u64 = 1024 * 1024;

/// Read `<home>/.ssh/config` and look for the line.
pub fn check(home: &Path, ssh_config: &Path) -> IncludeCheck {
    let path = home.join(".ssh/config");
    let read = std::fs::File::open(&path).and_then(|f| {
        let mut bytes = Vec::new();
        f.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        Ok(bytes)
    });
    match read {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => IncludeCheck::Missing,
        Err(e) => IncludeCheck::Unknown(format!("cannot read `{}`: {e}", path.display())),
        Ok(bytes) if bytes.len() as u64 > MAX_BYTES => IncludeCheck::Unknown(format!(
            "`{}` is larger than {MAX_BYTES} bytes",
            path.display()
        )),
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            if has_include(&text, &spellings(home, ssh_config)) {
                IncludeCheck::Present
            } else {
                IncludeCheck::Missing
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn sp() -> Vec<String> {
        spellings(
            Path::new("/home/a"),
            Path::new("/home/a/.local/state/envctl/ssh_config"),
        )
    }

    #[test]
    fn the_line_is_written_with_a_tilde_under_home_and_in_full_elsewhere() {
        let line = include_line(
            Path::new("/home/a"),
            Path::new("/home/a/.local/state/envctl/ssh_config"),
        );
        assert_eq!(line, "Include ~/.local/state/envctl/ssh_config");
        let line = include_line(Path::new("/home/a"), Path::new("/st/envctl/ssh_config"));
        assert_eq!(line, "Include /st/envctl/ssh_config");
    }

    #[test]
    fn found_with_a_tilde_or_in_full() {
        assert!(has_include(
            "Include ~/.local/state/envctl/ssh_config\nHost x\n",
            &sp()
        ));
        assert!(has_include(
            "Include /home/a/.local/state/envctl/ssh_config\n",
            &sp()
        ));
    }

    #[test]
    fn keyword_case_equals_sign_and_quotes() {
        for text in [
            "include ~/.local/state/envctl/ssh_config",
            "INCLUDE ~/.local/state/envctl/ssh_config",
            "Include=~/.local/state/envctl/ssh_config",
            "Include = ~/.local/state/envctl/ssh_config",
            "  \tInclude\t~/.local/state/envctl/ssh_config  ",
            "Include \"~/.local/state/envctl/ssh_config\"",
            "Include ~/.ssh/other ~/.local/state/envctl/ssh_config",
            "# a comment\n\nInclude ~/.local/state/envctl/ssh_config",
        ] {
            assert!(has_include(text, &sp()), "{text:?}");
        }
    }

    #[test]
    fn not_found_when_after_a_host_or_match_line() {
        for first in ["Host *", "host x", "Match all", "MATCH host y", "Host=z"] {
            let text = format!("{first}\nInclude ~/.local/state/envctl/ssh_config\n");
            assert!(!has_include(&text, &sp()), "{first}");
        }
    }

    #[test]
    fn not_found_when_it_names_something_else() {
        assert!(!has_include("Include ~/.ssh/other\n", &sp()));
        assert!(!has_include(
            "Include ~/.local/state/envctl/ssh_config2\n",
            &sp()
        ));
        assert!(!has_include(
            "# Include ~/.local/state/envctl/ssh_config\n",
            &sp()
        ));
        assert!(!has_include("", &sp()));
        assert!(!has_include(
            "IncludeX ~/.local/state/envctl/ssh_config\n",
            &sp()
        ));
    }

    fn home_with_config(text: Option<&str>) -> (tempfile::TempDir, std::path::PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().to_path_buf();
        if let Some(text) = text {
            std::fs::create_dir(home.join(".ssh")).unwrap();
            std::fs::write(home.join(".ssh/config"), text).unwrap();
        }
        (t, home)
    }

    #[test]
    fn reads_the_file_in_the_home_folder() {
        let state = Path::new("/st/envctl/ssh_config");
        let (_t, home) = home_with_config(Some("Include /st/envctl/ssh_config\n"));
        assert_eq!(check(&home, state), IncludeCheck::Present);
        let (_t, home) = home_with_config(Some("Host x\n"));
        assert_eq!(check(&home, state), IncludeCheck::Missing);
    }

    #[test]
    fn a_missing_file_means_the_line_is_missing() {
        let (_t, home) = home_with_config(None);
        assert_eq!(
            check(&home, Path::new("/st/ssh_config")),
            IncludeCheck::Missing
        );
    }

    #[test]
    fn an_unreadable_file_cannot_be_checked() {
        if crate::testutil::skip_as_root("an_unreadable_file_cannot_be_checked") {
            return;
        }
        let (_t, home) = home_with_config(Some("Host x\n"));
        let f = home.join(".ssh/config");
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o000)).unwrap();
        let r = check(&home, Path::new("/st/ssh_config"));
        assert!(matches!(r, IncludeCheck::Unknown(_)), "{r:?}");
    }
}

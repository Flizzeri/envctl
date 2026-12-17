//! The check that runs before anything else: Podman answers, is rootless,
//! and is version 5.0 or later. See "How it calls Podman" in
//! `docs/engine.md`.

use crate::engine::{EngineError, Runner, ask_podman};
use serde::Deserialize;
use std::time::Duration;

/// How long `podman info` gets. On macOS it asks the machine over SSH.
pub const PREFLIGHT_LIMIT: Duration = Duration::from_secs(20);

/// What the preflight read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodmanInfo {
    /// `version.Version`, as Podman printed it.
    pub version: String,
}

#[derive(Deserialize)]
struct Info {
    host: Host,
    version: Version,
}

#[derive(Deserialize)]
struct Host {
    security: Security,
}

#[derive(Deserialize)]
struct Security {
    rootless: bool,
}

#[derive(Deserialize)]
struct Version {
    #[serde(rename = "Version")]
    version: String,
}

/// The leading number of a version part: `0` in `0-rc1`.
fn number(part: &str) -> Option<u32> {
    let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Run `podman info` and refuse unless Podman answers, is rootless and is
/// version 5.0 or later.
pub fn preflight(runner: &dyn Runner) -> Result<PodmanInfo, EngineError> {
    let args = ["info", "--format", "json"];
    let stdout = ask_podman(runner, &args, PREFLIGHT_LIMIT)?;
    let bad = |reason: String| EngineError::BadOutput {
        command: "podman info --format json".into(),
        reason,
    };
    let info: Info = serde_json::from_slice(&stdout).map_err(|e| bad(e.to_string()))?;
    let version = info.version.version;
    let mut parts = version.split('.');
    let (Some(major), Some(_minor)) =
        (parts.next().and_then(number), parts.next().and_then(number))
    else {
        return Err(bad(format!(
            "`version.Version` is `{version}`, not a version"
        )));
    };
    if !info.host.security.rootless {
        return Err(EngineError::NotRootless);
    }
    if major < 5 {
        return Err(EngineError::TooOld { found: version });
    }
    Ok(PodmanInfo { version })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{INFO, Reply, Script, info_json};

    fn refused(script: &Script) -> String {
        preflight(script).unwrap_err().to_string()
    }

    #[test]
    fn a_rootless_podman_5_passes_and_the_version_is_returned() {
        let s = Script::podman_ok();
        assert_eq!(preflight(&s).unwrap().version, "5.8.11");
    }

    #[test]
    fn it_runs_podman_info_as_json_with_a_time_limit() {
        let s = Script::podman_ok();
        preflight(&s).unwrap();
        let calls = s.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "podman");
        assert_eq!(calls[0].1, ["info", "--format", "json"]);
        assert_eq!(calls[0].2, PREFLIGHT_LIMIT);
    }

    #[test]
    fn version_5_0_and_later_pass() {
        for v in ["5.0.0", "5.0.0-rc1", "5.8.11", "6.0.0", "10.1.0"] {
            let s = Script::new().on(INFO, Reply::Says(info_json(true, v)));
            assert_eq!(preflight(&s).unwrap().version, v);
        }
    }

    #[test]
    fn podman_not_answering_is_refused() {
        let e = refused(&Script::new().on(INFO, Reply::TimedOut));
        assert!(e.contains("podman info"), "{e}");
        assert!(e.contains("did not answer"), "{e}");
        let e = refused(&Script::new().on(INFO, Reply::Fails("cannot connect".into())));
        assert!(
            e.contains("did not answer") && e.contains("cannot connect"),
            "{e}"
        );
        let e = refused(&Script::new());
        assert!(e.contains("did not answer"), "{e}");
    }

    #[test]
    fn unreadable_output_is_refused() {
        for bad in [
            "",
            "not json",
            "[]",
            "{}",
            r#"{"host":{},"version":{"Version":"5.8.0"}}"#,
            r#"{"host":{"security":{}},"version":{"Version":"5.8.0"}}"#,
            r#"{"host":{"security":{"rootless":true}}}"#,
            r#"{"host":{"security":{"rootless":"yes"}},"version":{"Version":"5.8.0"}}"#,
            r#"{"host":{"security":{"rootless":true}},"version":{"Version":"five"}}"#,
            r#"{"host":{"security":{"rootless":true}},"version":{"Version":""}}"#,
        ] {
            let e = refused(&Script::new().on(INFO, Reply::Says(bad.into())));
            assert!(e.contains("cannot read the output"), "{bad}: {e}");
        }
    }

    #[test]
    fn a_rootful_podman_is_refused() {
        let e = refused(&Script::new().on(INFO, Reply::Says(info_json(false, "5.8.11"))));
        assert!(e.contains("not rootless"), "{e}");
        assert!(e.contains("host.security.rootless"), "{e}");
    }

    #[test]
    fn a_podman_older_than_5_0_is_refused_and_says_which() {
        for v in ["4.9.3", "4.0.0", "3.4.4"] {
            let e = refused(&Script::new().on(INFO, Reply::Says(info_json(true, v))));
            assert!(e.contains("older than 5.0") && e.contains(v), "{v}: {e}");
        }
    }
}

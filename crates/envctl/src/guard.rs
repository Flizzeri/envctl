//! Labels guard every change: a resource with an envctl name but without
//! the environment's labels is not touched. See "Names and labels" in
//! `docs/engine.md`.

use crate::commands::{Kind, exists, inspect};
use crate::engine::{ASK_LIMIT, EngineError, Runner, ask_podman};
use crate::names;
use std::collections::BTreeMap;

/// What is there under a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Absent,
    /// It exists and carries the environment's labels.
    Ours,
}

/// Where `podman <kind> inspect` puts the labels.
fn labels_at(kind: Kind) -> &'static str {
    match kind {
        Kind::Network => "/labels",
        Kind::Volume => "/Labels",
        Kind::Secret => "/Spec/Labels",
        Kind::Container => "/Config/Labels",
    }
}

/// Look for the resource `name` of an environment. If it exists without
/// both labels, refuse with [`EngineError::NotOurs`].
pub fn check_ours(
    runner: &dyn Runner,
    kind: Kind,
    env: &str,
    name: &str,
) -> Result<Presence, EngineError> {
    Ok(match inspect_ours(runner, kind, env, name)? {
        Some(_) => Presence::Ours,
        None => Presence::Absent,
    })
}

/// Like [`check_ours`], and for a resource that is ours, what `inspect`
/// said of it, for whoever needs more than that it is there.
pub fn inspect_ours(
    runner: &dyn Runner,
    kind: Kind,
    env: &str,
    name: &str,
) -> Result<Option<serde_json::Value>, EngineError> {
    let args = exists(kind, name);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // `exists` exits 1 for a resource that is not there. A podman that is
    // broken is found by the next command, which would fail the same way.
    let out = runner
        .run("podman", &args, ASK_LIMIT)
        .map_err(|e| EngineError::NotAnswering {
            command: format!("podman {}", args.join(" ")),
            reason: e.to_string(),
        })?;
    if !out.success {
        return Ok(None);
    }

    let command = inspect(kind, name);
    let text = ask_podman(
        runner,
        &command.iter().map(String::as_str).collect::<Vec<_>>(),
        ASK_LIMIT,
    )?;
    let bad = |reason: String| EngineError::BadOutput {
        command: format!("podman {}", command.join(" ")),
        reason,
    };
    let value: serde_json::Value = serde_json::from_slice(&text).map_err(|e| bad(e.to_string()))?;
    let item = match value.as_array().map(Vec::as_slice) {
        Some([item]) if item.is_object() => item,
        _ => return Err(bad("expected a list with one object".into())),
    };
    let found = match item.pointer(labels_at(kind)) {
        None | Some(serde_json::Value::Null) => BTreeMap::new(),
        Some(serde_json::Value::Object(map)) => map
            .iter()
            .map(|(k, v)| match v.as_str() {
                Some(v) => Ok((k.as_str(), v)),
                None => Err(bad(format!("the label `{k}` is not text"))),
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?,
        Some(_) => return Err(bad("the labels are not an object".into())),
    };
    let ours = names::labels(env).iter().all(|label| {
        label
            .split_once('=')
            .is_some_and(|(k, v)| found.get(k) == Some(&v))
    });
    if ours {
        Ok(Some(item.clone()))
    } else {
        Err(EngineError::NotOurs {
            kind: kind.word().into(),
            name: name.into(),
            env: env.into(),
        })
    }
}

/// The names of the environment's containers (proxy first, then workspace)
/// that do not exist. Only `exists` is asked: a container is there or it is
/// not, and whose it is is [`check_ours`]'s question.
pub fn missing_containers(runner: &dyn Runner, env: &str) -> Result<Vec<String>, EngineError> {
    let mut missing = Vec::new();
    for name in [names::proxy(env), names::workspace(env)] {
        let args = exists(Kind::Container, &name);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out =
            runner
                .run("podman", &refs, ASK_LIMIT)
                .map_err(|e| EngineError::NotAnswering {
                    command: format!("podman {}", args.join(" ")),
                    reason: e.to_string(),
                })?;
        if !out.success {
            missing.push(name);
        }
    }
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{Reply, Script};

    const KINDS: [Kind; 4] = [Kind::Network, Kind::Volume, Kind::Secret, Kind::Container];

    /// What `podman <kind> inspect` prints, with these labels
    /// (`None`: the field is absent). The field is where Podman puts it.
    fn inspected(kind: Kind, labels: Option<&str>) -> String {
        let l = |key: &str| labels.map_or(String::new(), |l| format!(r#","{key}":{l}"#));
        match kind {
            Kind::Network => format!(r#"[{{"name":"n","driver":"bridge"{}}}]"#, l("labels")),
            Kind::Volume => format!(r#"[{{"Name":"n","Driver":"local"{}}}]"#, l("Labels")),
            Kind::Secret => format!(
                r#"[{{"ID":"i","Spec":{{"Name":"n","Driver":{{"Name":"file"}}{}}}}}]"#,
                l("Labels")
            ),
            Kind::Container => format!(
                r#"[{{"Id":"i","Name":"n","Config":{{"Image":"x"{}}}}}]"#,
                l("Labels")
            ),
        }
    }

    fn script(kind: Kind, labels: Option<&str>) -> Script {
        Script::new()
            .on(&exists(kind, "n"), Reply::Says(String::new()))
            .on(&inspect_args(kind), Reply::Says(inspected(kind, labels)))
    }

    fn inspect_args(kind: Kind) -> Vec<String> {
        inspect(kind, "n")
    }

    const OURS: &str = r#"{"envctl.env":"p","envctl.managed":"1","other":"x"}"#;

    #[test]
    fn a_missing_resource_is_absent_and_only_exists_was_run() {
        for kind in KINDS {
            let s = Script::new().on(&exists(kind, "n"), Reply::Fails(String::new()));
            assert_eq!(check_ours(&s, kind, "p", "n").unwrap(), Presence::Absent);
            assert_eq!(s.commands(), [exists(kind, "n")]);
        }
    }

    #[test]
    fn a_resource_with_both_labels_is_ours() {
        for kind in KINDS {
            let s = script(kind, Some(OURS));
            assert_eq!(
                check_ours(&s, kind, "p", "n").unwrap(),
                Presence::Ours,
                "{kind:?}"
            );
            assert_eq!(s.commands(), [exists(kind, "n"), inspect(kind, "n")]);
        }
    }

    #[test]
    fn a_resource_without_the_labels_is_refused_and_named() {
        for kind in KINDS {
            for labels in [
                None,
                Some("null"),
                Some("{}"),
                Some(r#"{"envctl.env":"p"}"#),
                Some(r#"{"envctl.managed":"1"}"#),
                Some(r#"{"envctl.env":"p","envctl.managed":"0"}"#),
                Some(r#"{"envctl.env":"q","envctl.managed":"1"}"#),
            ] {
                let e = check_ours(&script(kind, labels), kind, "p", "n").unwrap_err();
                assert!(
                    matches!(e, EngineError::NotOurs { .. }),
                    "{kind:?} {labels:?}: {e}"
                );
                let msg = e.to_string();
                assert!(msg.contains(kind.word()) && msg.contains("`n`"), "{msg}");
                assert!(msg.contains("envctl.env=p"), "{msg}");
            }
        }
    }

    #[test]
    fn a_resource_that_cannot_be_inspected_or_read_is_refused() {
        let s = Script::new().on(&exists(Kind::Volume, "n"), Reply::Says(String::new()));
        let e = check_ours(&s, Kind::Volume, "p", "n").unwrap_err();
        assert!(matches!(e, EngineError::NotAnswering { .. }), "{e}");
        for bad in ["", "{}", "[]", "[1]", r#"[{"Labels":{"envctl.env":1}}]"#] {
            let s = Script::new()
                .on(&exists(Kind::Volume, "n"), Reply::Says(String::new()))
                .on(&inspect_args(Kind::Volume), Reply::Says(bad.into()));
            let e = check_ours(&s, Kind::Volume, "p", "n").unwrap_err();
            assert!(
                matches!(
                    e,
                    EngineError::BadOutput { .. } | EngineError::NotOurs { .. }
                ),
                "{bad}: {e}"
            );
        }
    }

    /// What `podman secret inspect <name>` really prints: no `--format`.
    fn real_secret(env: &str, labels: &str) -> String {
        format!(
            r#"[{{"ID":"c1260a5da8422b9c85d3e5cb4","CreatedAt":"2026-12-18T12:36:32.743827721+01:00","UpdatedAt":"2026-12-18T12:36:32.743827721+01:00","Spec":{{"Name":"envctl-{env}-hostkey","Driver":{{"Name":"file","Options":{{"path":"/x"}}}}{labels}}}}}]"#
        )
    }

    fn secret_script(output: String) -> Script {
        let name = "envctl-smoke-hostkey";
        Script::new()
            .on(&exists(Kind::Secret, name), Reply::Says(String::new()))
            .on(&inspect(Kind::Secret, name), Reply::Says(output))
    }

    #[test]
    fn the_secret_as_podman_prints_it_is_read_and_checked() {
        let name = "envctl-smoke-hostkey";
        let ours = secret_script(real_secret(
            "smoke",
            r#","Labels":{"envctl.env":"smoke","envctl.managed":"1"}"#,
        ));
        assert_eq!(
            check_ours(&ours, Kind::Secret, "smoke", name).unwrap(),
            Presence::Ours
        );
        assert_eq!(
            ours.commands()[1],
            ["secret", "inspect", "envctl-smoke-hostkey"]
        );
        for labels in [
            r#","Labels":{"envctl.env":"other","envctl.managed":"1"}"#,
            "",
        ] {
            let s = secret_script(real_secret("smoke", labels));
            let e = check_ours(&s, Kind::Secret, "smoke", name).unwrap_err();
            assert!(matches!(e, EngineError::NotOurs { .. }), "{labels}: {e}");
        }
    }

    #[test]
    fn output_that_is_not_json_is_refused_for_every_kind() {
        for kind in KINDS {
            let s = Script::new()
                .on(&exists(kind, "n"), Reply::Says(String::new()))
                .on(&inspect(kind, "n"), Reply::Says("json\n".into()));
            let e = check_ours(&s, kind, "p", "n").unwrap_err();
            assert!(matches!(e, EngineError::BadOutput { .. }), "{kind:?}: {e}");
            assert!(e.to_string().contains("does not guess"), "{e}");
        }
    }

    #[test]
    fn podman_not_answering_to_exists_is_refused() {
        let s = Script::new().on(&exists(Kind::Volume, "n"), Reply::TimedOut);
        let e = check_ours(&s, Kind::Volume, "p", "n").unwrap_err();
        assert!(matches!(e, EngineError::NotAnswering { .. }), "{e}");
    }

    #[test]
    fn the_missing_containers_are_named_proxy_first_and_only_exists_is_asked() {
        let both = |proxy: bool, ws: bool| {
            let reply = |there: bool| {
                if there {
                    Reply::Says(String::new())
                } else {
                    Reply::Fails(String::new())
                }
            };
            Script::new()
                .on(&["container", "exists", "envctl-p-proxy"], reply(proxy))
                .on(&["container", "exists", "envctl-p-ws"], reply(ws))
        };
        for (proxy, ws, expected) in [
            (true, true, vec![]),
            (false, true, vec!["envctl-p-proxy"]),
            (true, false, vec!["envctl-p-ws"]),
            (false, false, vec!["envctl-p-proxy", "envctl-p-ws"]),
        ] {
            let s = both(proxy, ws);
            assert_eq!(missing_containers(&s, "p").unwrap(), expected);
            assert_eq!(
                s.commands(),
                [
                    exists(Kind::Container, "envctl-p-proxy"),
                    exists(Kind::Container, "envctl-p-ws")
                ]
            );
        }
        let e = missing_containers(&Script::new(), "p").unwrap_err();
        assert!(matches!(e, EngineError::NotAnswering { .. }), "{e}");
    }
}

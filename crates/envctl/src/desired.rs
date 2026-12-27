//! The desired environment: what `plan` works out and saves, and what
//! `apply` records once it is done. It is engine-independent: engine
//! resource names are the engine layer's business.

use envctl_config::{Access, Environment, HostKind, Kex, Mount, MountCheck, Validated};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The version of the saved documents.
pub const SCHEMA: u32 = 1;

pub use crate::names::WORKSPACE_IMAGE;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Desired {
    pub schema: u32,
    pub name: String,
    pub engine: EngineName,
    pub proxy: Proxy,
    pub workspace: Workspace,
    /// Host mount points `apply` will create, in mount order.
    pub to_create: Vec<ToCreate>,
    /// `rw` folder mounts whose host folder lacks group write, which `apply`
    /// adds. Like `to_create`, it is work to do, not state to compare.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_write: Vec<GroupWrite>,
    pub ssh: SshEntry,
    /// The number of each `volume` mount's volume, by its `at`: every one
    /// ever given, including those whose `at` is gone and whose volume is
    /// kept. Only `apply` sets it; a plan leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volumes: Option<BTreeMap<String, u32>>,
}

/// What `applied.json` holds: what was applied, and the exact text of the
/// environment file it was worked out from, so `status` can tell by content
/// whether the file has changed since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub desired: Desired,
    pub source: String,
}

#[derive(Serialize)]
struct AppliedOut<'a> {
    #[serde(flatten)]
    desired: &'a Desired,
    source: &'a str,
}

impl Serialize for Applied {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        AppliedOut {
            desired: &self.desired,
            source: &self.source,
        }
        .serialize(s)
    }
}

impl<'de> Deserialize<'de> for Applied {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let serde_json::Value::Object(mut map) = serde_json::Value::deserialize(d)? else {
            return Err(D::Error::custom("not a JSON object"));
        };
        let source = match map.remove("source") {
            Some(serde_json::Value::String(s)) => s,
            Some(_) => return Err(D::Error::custom("`source` is not text")),
            None => return Err(D::Error::custom("missing field `source`")),
        };
        let desired =
            serde_json::from_value(serde_json::Value::Object(map)).map_err(D::Error::custom)?;
        Ok(Self { desired, source })
    }
}

/// Plan refuses Docker, so a desired environment can only be Podman's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineName {
    Podman,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proxy {
    /// The rules' canonical texts, in file order.
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub image: String,
    pub mounts: Vec<DMount>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SshEntry {
    pub alias: String,
    /// The key exchange setting, which the entry in `ssh_config` is
    /// written from.
    pub kex: KexName,
}

/// `ssh.kex`, as saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KexName {
    #[serde(rename = "pq-only")]
    PqOnly,
    #[serde(rename = "pq-preferred")]
    PqPreferred,
}

impl KexName {
    pub fn kex(self) -> Kex {
        match self {
            Self::PqOnly => Kex::PqOnly,
            Self::PqPreferred => Kex::PqPreferred,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KindName {
    Directory,
    File,
}

impl KindName {
    pub fn word(self) -> &'static str {
        match self {
            Self::Directory => "directory",
            Self::File => "file",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessName {
    Ro,
    Rw,
}

/// A host folder that gets group write: the `rw` folder mount it is under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupWrite {
    /// Where the mount appears in the container.
    pub at: String,
    /// The mount's resolved host path.
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToCreate {
    pub path: String,
    pub kind: KindName,
}

/// One mount, carrying what validation found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum DMount {
    Bind {
        at: String,
        access: AccessName,
        /// The host path as written.
        host: String,
        resolved: String,
        kind: KindName,
        sensitive: bool,
        /// Credential locations covered (only with `sensitive`).
        credentials: Vec<String>,
    },
    Volume {
        at: String,
    },
    Hidden {
        at: String,
        /// The host path covered.
        host: String,
        kind: KindName,
    },
    Redacted {
        at: String,
        /// The host path covered.
        host: String,
        show: Vec<String>,
    },
}

impl DMount {
    /// Where the mount appears in the container.
    pub fn at(&self) -> &str {
        match self {
            Self::Bind { at, .. }
            | Self::Volume { at }
            | Self::Hidden { at, .. }
            | Self::Redacted { at, .. } => at,
        }
    }
}

fn kind(k: HostKind) -> KindName {
    match k {
        HostKind::Directory => KindName::Directory,
        HostKind::File => KindName::File,
    }
}

fn shown(p: &std::path::Path) -> String {
    p.display().to_string()
}

impl Desired {
    /// What the environment should be, from the parsed file and what
    /// validation found. `plan` refuses Docker before it gets here.
    pub fn build(env: &Environment, validated: &Validated) -> Self {
        let mut to_create: Vec<ToCreate> = Vec::new();
        let mut add = |items: &[envctl_config::ToCreate]| {
            for t in items {
                let item = ToCreate {
                    path: shown(&t.path),
                    kind: kind(t.kind),
                };
                if !to_create.contains(&item) {
                    to_create.push(item);
                }
            }
        };
        let mut mounts = Vec::new();
        for v in &validated.mounts {
            let at = match &v.mount {
                Mount::Bind { at, .. }
                | Mount::Volume { at }
                | Mount::Hidden { at }
                | Mount::Redacted { at, .. } => at.as_str().to_owned(),
            };
            let item = match (&v.mount, &v.check) {
                (
                    Mount::Bind {
                        host,
                        access,
                        sensitive,
                        ..
                    },
                    MountCheck::Bind {
                        resolved,
                        kind: k,
                        credentials,
                        to_create: tc,
                    },
                ) => {
                    add(tc);
                    DMount::Bind {
                        at,
                        access: match access {
                            Access::ReadOnly => AccessName::Ro,
                            Access::ReadWrite => AccessName::Rw,
                        },
                        host: host.as_str().to_owned(),
                        resolved: shown(resolved),
                        kind: kind(*k),
                        sensitive: *sensitive,
                        credentials: credentials.iter().map(|c| shown(c)).collect(),
                    }
                }
                (_, MountCheck::Volume { to_create: tc }) => {
                    add(tc);
                    DMount::Volume { at }
                }
                (Mount::Hidden { .. }, MountCheck::Covered { host, kind: k, .. }) => {
                    DMount::Hidden {
                        at,
                        host: shown(host),
                        kind: kind(*k),
                    }
                }
                (Mount::Redacted { show, .. }, MountCheck::Covered { host, .. }) => {
                    DMount::Redacted {
                        at,
                        host: shown(host),
                        show: show.iter().map(|s| s.as_str().to_owned()).collect(),
                    }
                }
                // Validation pairs every mount with its own kind of check.
                _ => continue,
            };
            mounts.push(item);
        }
        Self {
            schema: SCHEMA,
            name: env.name.as_str().to_owned(),
            engine: EngineName::Podman,
            proxy: Proxy {
                allow: env.network.allow.iter().map(ToString::to_string).collect(),
            },
            workspace: Workspace {
                image: WORKSPACE_IMAGE.to_owned(),
                mounts,
            },
            to_create,
            group_write: Vec::new(),
            ssh: SshEntry {
                alias: format!("envctl-{}", env.name.as_str()),
                kex: match env.ssh.kex {
                    Kex::PqOnly => KexName::PqOnly,
                    Kex::PqPreferred => KexName::PqPreferred,
                },
            },
            volumes: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::sample;

    #[test]
    fn round_trips_through_json() {
        let d = sample();
        let text = serde_json::to_string(&d).unwrap();
        assert_eq!(serde_json::from_str::<Desired>(&text).unwrap(), d);
    }

    #[test]
    fn the_json_shape_is_the_documented_one() {
        let v = serde_json::to_value(sample()).unwrap();
        assert_eq!(v["schema"], 1);
        assert_eq!(v["engine"], "podman");
        assert_eq!(v["proxy"]["allow"][0], "registry.npmjs.org");
        assert_eq!(v["workspace"]["image"], "localhost/envctl-workspace:dev");
        assert_eq!(v["workspace"]["mounts"][0]["type"], "bind");
        assert_eq!(v["workspace"]["mounts"][0]["access"], "rw");
        assert_eq!(v["workspace"]["mounts"][1]["type"], "hidden");
        assert_eq!(v["workspace"]["mounts"][2]["show"][0], "PORT");
        assert_eq!(v["workspace"]["mounts"][3]["type"], "volume");
        assert_eq!(v["to_create"][0]["kind"], "directory");
        assert_eq!(v["ssh"]["alias"], "envctl-proj");
    }

    #[test]
    fn an_applied_record_is_the_desired_environment_plus_the_files_text() {
        let a = crate::testutil::sample_applied();
        let v = serde_json::to_value(&a).unwrap();
        assert_eq!(v["source"], a.source.as_str());
        assert_eq!(v["name"], "proj");
        assert_eq!(v["schema"], 1);
        assert_eq!(v["workspace"]["image"], "localhost/envctl-workspace:dev");
        assert_eq!(serde_json::from_value::<Applied>(v).unwrap(), a);
        // A plan is not a record, and has no `source`.
        let plan = serde_json::to_value(sample()).unwrap();
        assert!(plan.get("source").is_none());
    }

    #[test]
    fn a_record_without_source_or_with_an_unknown_field_is_refused() {
        let good = serde_json::to_value(crate::testutil::sample_applied()).unwrap();
        let mut v = good.clone();
        v.as_object_mut().unwrap().remove("source");
        let e = serde_json::from_value::<Applied>(v)
            .unwrap_err()
            .to_string();
        assert!(e.contains("source"), "{e}");
        let mut v = good.clone();
        v["source"] = 7.into();
        assert!(serde_json::from_value::<Applied>(v).is_err());
        let mut v = good;
        v["extra"] = 1.into();
        assert!(serde_json::from_value::<Applied>(v).is_err());
    }
    #[test]
    fn a_plan_leaves_the_volume_numbers_out_and_a_record_keeps_them() {
        let d = sample();
        assert!(d.volumes.is_none());
        let v = serde_json::to_value(&d).unwrap();
        assert!(v.get("volumes").is_none(), "{v}");
        let mut d = sample();
        d.volumes = Some([("/home/agent/.cache".to_owned(), 1)].into());
        let text = serde_json::to_string(&d).unwrap();
        assert!(
            text.contains(r#""volumes":{"/home/agent/.cache":1}"#),
            "{text}"
        );
        assert_eq!(serde_json::from_str::<Desired>(&text).unwrap(), d);
    }

    #[test]
    fn a_record_without_volume_numbers_still_reads() {
        let text = serde_json::to_string(&sample()).unwrap();
        assert_eq!(
            serde_json::from_str::<Desired>(&text).unwrap().volumes,
            None
        );
    }

    #[test]
    fn unknown_fields_and_docker_are_refused_on_reading() {
        let mut v = serde_json::to_value(sample()).unwrap();
        v["extra"] = 1.into();
        assert!(serde_json::from_value::<Desired>(v).is_err());
        let mut v = serde_json::to_value(sample()).unwrap();
        v["engine"] = "docker".into();
        assert!(serde_json::from_value::<Desired>(v).is_err());
        let mut v = serde_json::to_value(sample()).unwrap();
        v["workspace"]["mounts"][3]["extra"] = 1.into();
        assert!(serde_json::from_value::<Desired>(v).is_err());
    }
}

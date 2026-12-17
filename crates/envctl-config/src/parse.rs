//! The strict serde layer and its conversion into the typed model.

use std::collections::HashMap;
use std::ops::Range;

use envctl_egress::Rule;
use serde::Deserialize;
use serde::de::IgnoredAny;
use toml::Spanned;

use crate::error::{ConfigError, ConfigErrors, Position};
use crate::model::{
    Access, ContainerPath, Engine, EnvVarName, Environment, HostPath, Kex, Mount, Name, Network,
    Ssh, Toolchain, ValueError,
};
use crate::{MAX_ALLOW_ENTRIES, MAX_INPUT_BYTES, MAX_MOUNTS, MAX_TOOLCHAINS, SCHEMA_VERSION};

type Text = Spanned<String>;
type Items<T> = Spanned<Vec<Spanned<T>>>;

#[derive(Deserialize)]
struct VersionProbe {
    envctl: Option<Spanned<toml::Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    #[allow(dead_code)]
    envctl: IgnoredAny,
    name: Option<Text>,
    engine: Option<Text>,
    toolchains: Option<Items<String>>,
    mounts: Option<Items<RawMount>>,
    network: Option<RawNetwork>,
    ssh: Option<RawSsh>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMount {
    at: Option<Text>,
    mode: Option<Text>,
    host: Option<Text>,
    show: Option<Items<String>>,
    sensitive: Option<Spanned<bool>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNetwork {
    allow: Option<Items<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSsh {
    kex: Option<Text>,
}

/// Short values without control characters are quoted; others are left out.
fn quoted(value: &str) -> String {
    if value.chars().count() <= 40 && !value.chars().any(char::is_control) {
        format!(" `{value}`")
    } else {
        String::new()
    }
}

fn document_error(input: &str, e: &toml::de::Error) -> ConfigErrors {
    let position = e.span().map(|s| Position::at(input, s.start));
    ConfigErrors::single(ConfigError::new("document", position, e.message()))
}

fn check_version(input: &str) -> Result<(), ConfigErrors> {
    let probe: VersionProbe = toml::from_str(input).map_err(|e| document_error(input, &e))?;
    let fail = |position, message: String| {
        Err(ConfigErrors::single(ConfigError::new(
            "envctl", position, message,
        )))
    };
    let Some(v) = probe.envctl else {
        return fail(
            None,
            format!("`envctl` is required: the file must start with `envctl = {SCHEMA_VERSION}`"),
        );
    };
    let position = Some(Position::at(input, v.span().start));
    match v.get_ref() {
        toml::Value::Integer(i) if *i >= 1 && *i <= i64::from(SCHEMA_VERSION) => Ok(()),
        toml::Value::Integer(i) if *i > i64::from(SCHEMA_VERSION) => fail(
            position,
            format!(
                "this file is written for schema version {i}, which needs a newer envctl; \
                 this envctl reads version {SCHEMA_VERSION}"
            ),
        ),
        _ => fail(
            position,
            format!("`envctl` must be a positive integer, such as `envctl = {SCHEMA_VERSION}`"),
        ),
    }
}

pub(crate) fn parse(input: &str) -> Result<Environment, ConfigErrors> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(ConfigErrors::single(ConfigError::new(
            "document",
            None,
            format!(
                "the file is {} bytes; the limit is 64 KiB, so it was not parsed",
                input.len()
            ),
        )));
    }
    check_version(input)?;
    let raw: Raw = toml::from_str(input).map_err(|e| document_error(input, &e))?;
    let mut c = Converter {
        input,
        errors: Vec::new(),
    };
    let env = c.environment(raw);
    match (ConfigErrors::from_vec(c.errors), env) {
        (Some(errors), _) => Err(errors),
        (None, Some(env)) => Ok(env),
        // Unreachable in practice: no error means every part converted.
        (None, None) => Err(ConfigErrors::single(ConfigError::new(
            "document",
            None,
            "the file could not be converted",
        ))),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Rw,
    Ro,
    Volume,
    Hidden,
    Redacted,
}

impl Kind {
    fn is_bind(self) -> bool {
        matches!(self, Kind::Rw | Kind::Ro)
    }

    fn label(self) -> &'static str {
        match self {
            Kind::Rw => "rw",
            Kind::Ro => "ro",
            Kind::Volume => "volume",
            Kind::Hidden => "hidden",
            Kind::Redacted => "redacted",
        }
    }
}

struct Converter<'a> {
    input: &'a str,
    errors: Vec<ConfigError>,
}

impl Converter<'_> {
    fn error(&mut self, path: impl Into<String>, span: Option<&Range<usize>>, msg: String) {
        let position = span.map(|s| Position::at(self.input, s.start));
        self.errors.push(ConfigError::new(path, position, msg));
    }

    /// Run a newtype check on `value`, recording a refusal at `path`.
    fn check<T>(
        &mut self,
        path: String,
        what: &str,
        value: &Text,
        build: impl FnOnce(&str) -> Result<T, ValueError>,
    ) -> Option<T> {
        match build(value.get_ref()) {
            Ok(v) => Some(v),
            Err(rule) => {
                let msg = format!("{what}{} is refused: {rule}", quoted(value.get_ref()));
                self.error(path, Some(value.span()).as_ref(), msg);
                None
            }
        }
    }

    /// Refuse a list longer than `max`. Returns whether it is within the limit.
    fn within_limit<T>(&mut self, path: &str, what: &str, list: &Items<T>, max: usize) -> bool {
        let n = list.get_ref().len();
        if n > max {
            let msg = format!("at most {max} {what} are allowed, this file has {n}");
            self.error(path, Some(list.span()).as_ref(), msg);
            return false;
        }
        true
    }

    fn environment(&mut self, raw: Raw) -> Option<Environment> {
        let name = match &raw.name {
            None => {
                self.error("name", None, "`name` is required".into());
                None
            }
            Some(n) => self.check("name".into(), "name", n, Name::new),
        };
        let engine = match &raw.engine {
            None => Some(Engine::default()),
            Some(e) => match e.get_ref().as_str() {
                "podman" => Some(Engine::Podman),
                "docker" => Some(Engine::Docker),
                other => {
                    let msg = format!(
                        "engine{} is refused: it must be `podman` or `docker`",
                        quoted(other)
                    );
                    self.error("engine", Some(e.span()).as_ref(), msg);
                    None
                }
            },
        };
        let toolchains = self.toolchains(raw.toolchains.as_ref());
        let mounts = self.mounts(raw.mounts.as_ref());
        let allow = self.allow(raw.network.as_ref().and_then(|n| n.allow.as_ref()));
        let kex = self.kex(raw.ssh.as_ref().and_then(|s| s.kex.as_ref()));
        Some(Environment {
            schema_version: SCHEMA_VERSION,
            name: name?,
            engine: engine?,
            toolchains: toolchains?,
            mounts: mounts?,
            network: Network { allow: allow? },
            ssh: Ssh { kex: kex? },
        })
    }

    fn toolchains(&mut self, list: Option<&Items<String>>) -> Option<Vec<Toolchain>> {
        let Some(list) = list else {
            return Some(Vec::new());
        };
        if !self.within_limit("toolchains", "toolchains", list, MAX_TOOLCHAINS) {
            return None;
        }
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut out = Some(Vec::new());
        for (i, item) in list.get_ref().iter().enumerate() {
            let path = format!("toolchains[{i}]");
            let Some(t) = self.check(path.clone(), "toolchain", item, Toolchain::new) else {
                out = None;
                continue;
            };
            if let Some(first) = seen.get(t.name()) {
                let msg = format!(
                    "toolchain `{}` appears more than once (first at toolchains[{first}]); \
                     a toolchain name may appear at most once",
                    t.name()
                );
                self.error(path, Some(item.span()).as_ref(), msg);
                out = None;
                continue;
            }
            seen.insert(t.name().to_owned(), i);
            if let Some(v) = out.as_mut() {
                v.push(t);
            }
        }
        out
    }

    fn allow(&mut self, list: Option<&Items<String>>) -> Option<Vec<Rule>> {
        let Some(list) = list else {
            return Some(Vec::new());
        };
        if !self.within_limit("network.allow", "allow entries", list, MAX_ALLOW_ENTRIES) {
            return None;
        }
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut out = Some(Vec::new());
        for (i, item) in list.get_ref().iter().enumerate() {
            let path = format!("network.allow[{i}]");
            let entry = match Rule::parse(item.get_ref()) {
                Ok(rule) => rule,
                Err(e) => {
                    let msg = format!("allow entry{} is refused: {e}", quoted(item.get_ref()));
                    self.error(path, Some(item.span()).as_ref(), msg);
                    out = None;
                    continue;
                }
            };
            let canonical = entry.to_string();
            if let Some(first) = seen.get(&canonical) {
                let msg = format!(
                    "allow entry{} is a duplicate of network.allow[{first}]; \
                     each entry may appear at most once",
                    quoted(&canonical)
                );
                self.error(path, Some(item.span()).as_ref(), msg);
                out = None;
                continue;
            }
            seen.insert(canonical, i);
            if let Some(v) = out.as_mut() {
                v.push(entry);
            }
        }
        out
    }

    fn kex(&mut self, kex: Option<&Text>) -> Option<Kex> {
        let Some(k) = kex else {
            return Some(Kex::default());
        };
        match k.get_ref().as_str() {
            "pq-only" => Some(Kex::PqOnly),
            "pq-preferred" => Some(Kex::PqPreferred),
            other => {
                let msg = format!(
                    "ssh.kex{} is refused: it must be `pq-only` or `pq-preferred`",
                    quoted(other)
                );
                self.error("ssh.kex", Some(k.span()).as_ref(), msg);
                None
            }
        }
    }

    fn mounts(&mut self, list: Option<&Items<RawMount>>) -> Option<Vec<Mount>> {
        let Some(list) = list else {
            return Some(Vec::new());
        };
        if !self.within_limit("mounts", "mounts", list, MAX_MOUNTS) {
            return None;
        }
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut out = Some(Vec::new());
        for (i, item) in list.get_ref().iter().enumerate() {
            match self.mount(i, item, &mut seen) {
                Some(m) => {
                    if let Some(v) = out.as_mut() {
                        v.push(m);
                    }
                }
                None => out = None,
            }
        }
        out
    }

    fn mount(
        &mut self,
        i: usize,
        item: &Spanned<RawMount>,
        seen: &mut HashMap<String, usize>,
    ) -> Option<Mount> {
        let m = item.get_ref();
        let whole = item.span();
        let base = format!("mounts[{i}]");

        let at = match &m.at {
            None => {
                self.error(
                    format!("{base}.at"),
                    Some(&whole),
                    "`at` is required: every mount needs a container path".into(),
                );
                None
            }
            Some(at) => {
                let checked = self.check(format!("{base}.at"), "at", at, ContainerPath::new);
                match checked {
                    Some(p) => match seen.get(p.as_str()) {
                        Some(first) => {
                            let msg = format!(
                                "at{} is already used by mounts[{first}]; \
                                 no two mounts may have the same `at`",
                                quoted(p.as_str())
                            );
                            self.error(format!("{base}.at"), Some(at.span()).as_ref(), msg);
                            None
                        }
                        None => {
                            seen.insert(p.as_str().to_owned(), i);
                            Some(p)
                        }
                    },
                    None => None,
                }
            }
        };

        let kind = match &m.mode {
            None => {
                self.error(
                    format!("{base}.mode"),
                    Some(&whole),
                    "`mode` is required: there is no default access to a host path; \
                     use one of `rw`, `ro`, `volume`, `hidden`, `redacted`"
                        .into(),
                );
                None
            }
            Some(mode) => match mode.get_ref().as_str() {
                "rw" => Some(Kind::Rw),
                "ro" => Some(Kind::Ro),
                "volume" => Some(Kind::Volume),
                "hidden" => Some(Kind::Hidden),
                "redacted" => Some(Kind::Redacted),
                other => {
                    let msg = format!(
                        "mode{} is refused: it must be one of `rw`, `ro`, `volume`, \
                         `hidden`, `redacted`",
                        quoted(other)
                    );
                    self.error(format!("{base}.mode"), Some(mode.span()).as_ref(), msg);
                    None
                }
            },
        };
        let kind = kind?;
        let label = kind.label();

        // host
        let host = match (&m.host, kind.is_bind()) {
            (Some(h), true) => self.check(format!("{base}.host"), "host", h, HostPath::new),
            (None, true) => {
                self.error(
                    format!("{base}.host"),
                    Some(&whole),
                    format!("`host` is required on a `{label}` mount"),
                );
                None
            }
            (Some(h), false) => {
                self.error(
                    format!("{base}.host"),
                    Some(h.span()).as_ref(),
                    format!("`host` is not allowed on a `{label}` mount: it takes no host path"),
                );
                None
            }
            (None, false) => None,
        };

        // sensitive
        let sensitive = match (&m.sensitive, kind.is_bind()) {
            (Some(s), true) => *s.get_ref(),
            (Some(s), false) => {
                self.error(
                    format!("{base}.sensitive"),
                    Some(s.span()).as_ref(),
                    format!("`sensitive` is not allowed on a `{label}` mount: only `rw` and `ro` mounts can be sensitive"),
                );
                false
            }
            (None, _) => false,
        };

        // show
        let mut show = Some(Vec::new());
        match (&m.show, kind == Kind::Redacted) {
            (Some(list), true) => show = self.show(&base, list),
            (Some(list), false) => self.error(
                format!("{base}.show"),
                Some(list.span()).as_ref(),
                format!(
                    "`show` is not allowed on a `{label}` mount: only `redacted` mounts have it"
                ),
            ),
            (None, _) => {}
        }

        let at = at?;
        Some(match kind {
            Kind::Rw | Kind::Ro => Mount::Bind {
                host: host?,
                at,
                access: if kind == Kind::Rw {
                    Access::ReadWrite
                } else {
                    Access::ReadOnly
                },
                sensitive,
            },
            Kind::Volume => Mount::Volume { at },
            Kind::Hidden => Mount::Hidden { at },
            Kind::Redacted => Mount::Redacted { at, show: show? },
        })
    }

    fn show(&mut self, base: &str, list: &Items<String>) -> Option<Vec<EnvVarName>> {
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut out = Some(Vec::new());
        for (j, item) in list.get_ref().iter().enumerate() {
            let path = format!("{base}.show[{j}]");
            let Some(name) = self.check(path.clone(), "show entry", item, EnvVarName::new) else {
                out = None;
                continue;
            };
            if let Some(first) = seen.get(name.as_str()) {
                let msg = format!(
                    "show entry{} is a duplicate of show[{first}]; each name may appear at most once",
                    quoted(name.as_str())
                );
                self.error(path, Some(item.span()).as_ref(), msg);
                out = None;
                continue;
            }
            seen.insert(name.as_str().to_owned(), j);
            if let Some(v) = out.as_mut() {
                v.push(name);
            }
        }
        out
    }
}

//! The typed environment. Newtypes can only be built through their checks.

use std::fmt;

/// Why a value was refused: the rule it broke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueError(pub(crate) String);

impl fmt::Display for ValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ValueError {}

macro_rules! text_newtype {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
    };
}

text_newtype!(
    /// Environment name.
    Name
);
text_newtype!(
    /// Absolute path inside the container.
    ContainerPath
);
text_newtype!(
    /// Host path, as written.
    HostPath
);
text_newtype!(
    /// Dotenv variable name.
    EnvVarName
);
text_newtype!(
    /// One egress allow entry, as written.
    AllowEntry
);

fn err<T>(rule: impl Into<String>) -> Result<T, ValueError> {
    Err(ValueError(rule.into()))
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn is_lower_name_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
}

impl Name {
    /// 1 to 32 characters: lowercase ASCII letters, digits and `-`; starts
    /// with a letter; does not end with `-`; has no `--`.
    pub fn new(s: &str) -> Result<Self, ValueError> {
        if s.is_empty() {
            return err("must be 1 to 32 characters, this is empty");
        }
        let n = s.chars().count();
        if n > 32 {
            return err(format!("must be 1 to 32 characters, this has {n}"));
        }
        if !s.chars().all(is_lower_name_char) {
            return err(if s.is_ascii() {
                "may only contain lowercase ASCII letters (a-z), digits and `-`"
            } else {
                "may only contain ASCII characters: lowercase letters (a-z), digits and `-`"
            });
        }
        if !s.starts_with(|c: char| c.is_ascii_lowercase()) {
            return err("must start with a letter (a-z)");
        }
        if s.ends_with('-') {
            return err("must not end with `-`");
        }
        if s.contains("--") {
            return err("must not contain `--`");
        }
        Ok(Self(s.to_owned()))
    }
}

impl ContainerPath {
    /// Absolute, not `/`, no empty, `.` or `..` components, no trailing `/`,
    /// no control characters.
    pub fn new(s: &str) -> Result<Self, ValueError> {
        if has_control(s) {
            return err("must not contain control characters");
        }
        if !s.starts_with('/') {
            return err("must be absolute (start with `/`)");
        }
        if s == "/" {
            return err("must not be the root `/`");
        }
        if s.ends_with('/') {
            return err("must not have a trailing `/`");
        }
        for component in s.split('/').skip(1) {
            match component {
                "" => return err("must not have an empty component (`//`)"),
                "." => return err("must not have a `.` component"),
                ".." => return err("must not have a `..` component"),
                _ => {}
            }
        }
        Ok(Self(s.to_owned()))
    }
}

impl HostPath {
    /// Absolute, or `~` or starting with `~/`; kept as written.
    pub fn new(s: &str) -> Result<Self, ValueError> {
        if s.is_empty() {
            return err("must not be empty");
        }
        if has_control(s) {
            return err("must not contain control characters");
        }
        if s.starts_with('/') || s == "~" || s.starts_with("~/") {
            return Ok(Self(s.to_owned()));
        }
        if s.starts_with('~') {
            return err("`~user/...` is not supported, only `~` and `~/...`");
        }
        err("must be absolute (start with `/`) or start with `~/`, not relative")
    }
}

impl EnvVarName {
    /// An ASCII letter or `_`, then ASCII letters, digits or `_`.
    pub fn new(s: &str) -> Result<Self, ValueError> {
        if s.is_empty() {
            return err("must not be empty");
        }
        if !s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            return err("must start with an ASCII letter or `_`");
        }
        if !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return err("may only contain ASCII letters, digits and `_`");
        }
        Ok(Self(s.to_owned()))
    }
}

impl AllowEntry {
    /// Non-empty, no whitespace or control characters.
    pub fn new(s: &str) -> Result<Self, ValueError> {
        if s.is_empty() {
            return err("must not be empty");
        }
        if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return err("must not contain whitespace or control characters");
        }
        Ok(Self(s.to_owned()))
    }
}

/// A toolchain request, `name@version`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Toolchain {
    name: String,
    version: String,
}

impl Toolchain {
    /// `name@version` with exactly one `@`. The name is lowercase ASCII
    /// letters, digits and `-`, starting with a letter. The version is
    /// non-empty ASCII letters, digits, `.`, `-` and `_`.
    pub fn new(s: &str) -> Result<Self, ValueError> {
        let mut parts = s.split('@');
        let (Some(name), Some(version), None) = (parts.next(), parts.next(), parts.next()) else {
            return err("must be `name@version` with exactly one `@`");
        };
        let name_ok = name.starts_with(|c: char| c.is_ascii_lowercase())
            && name.chars().all(is_lower_name_char);
        if !name_ok {
            return err(
                "toolchain name must be lowercase ASCII letters, digits and `-`, starting with a letter",
            );
        }
        let version_ok = !version.is_empty()
            && version
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        if !version_ok {
            return err(
                "toolchain version must be non-empty ASCII letters, digits, `.`, `-` and `_`",
            );
        }
        Ok(Self {
            name: name.to_owned(),
            version: version.to_owned(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn version(&self) -> &str {
        &self.version
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Engine {
    #[default]
    Podman,
    Docker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kex {
    #[default]
    PqOnly,
    PqPreferred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    ReadOnly,
    ReadWrite,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mount {
    Bind {
        host: HostPath,
        at: ContainerPath,
        access: Access,
        sensitive: bool,
    },
    Volume {
        at: ContainerPath,
    },
    Hidden {
        at: ContainerPath,
    },
    Redacted {
        at: ContainerPath,
        show: Vec<EnvVarName>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Network {
    pub allow: Vec<AllowEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ssh {
    pub kex: Kex,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    pub schema_version: u32,
    pub name: Name,
    pub engine: Engine,
    pub toolchains: Vec<Toolchain>,
    pub mounts: Vec<Mount>,
    pub network: Network,
    pub ssh: Ssh,
}

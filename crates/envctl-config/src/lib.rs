//! Parsing of envctl environment files. See `docs/configuration.md`.

mod error;
mod hostfs;
mod model;
mod nesting;
mod parse;
mod protected;
mod redact;
#[cfg(feature = "testing")]
pub mod testing;
mod tiers;
mod validate;

pub use error::{ConfigError, ConfigErrors, Position};
pub use hostfs::{FileKind, FsError, HostFs, Identity, Meta, StdFs, contains, is_inside};
pub use model::{
    Access, ContainerPath, Engine, EnvVarName, Environment, HostPath, Kex, Mount, Name, Network,
    Ssh, Toolchain, ValueError,
};

/// The schema version this envctl reads.
pub const SCHEMA_VERSION: u32 = 1;
/// Largest accepted file, in bytes (64 KiB).
pub const MAX_INPUT_BYTES: usize = 64 * 1024;
pub const MAX_MOUNTS: usize = 256;
pub const MAX_TOOLCHAINS: usize = 64;
pub const MAX_ALLOW_ENTRIES: usize = 1024;

/// Parse an environment file into a typed [`Environment`], or report every
/// error found. Never touches the filesystem.
pub fn parse(input: &str) -> Result<Environment, ConfigErrors> {
    parse::parse(input)
}

pub use protected::{Match, ProtectedLocation, credential_locations, refused_locations};
pub use redact::{HIDDEN_NOTE, RedactError, redact, shown_but_absent};
pub use validate::{
    HostKind, Inputs, MountCheck, Platform, ToCreate, Validated, ValidatedMount, Warning, validate,
};

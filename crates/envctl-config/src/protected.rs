//! The locations validation protects, kept in one place. See
//! `docs/validation.md`, "Tiers".
//!
//! [`refused_locations`] and [`credential_locations`] list them, for the
//! checks and for a later `plan --explain`.

use crate::validate::{Inputs, Platform};
use std::path::{Path, PathBuf};

/// How a mount's resolved path must relate to a location for it to apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
    /// The mount is, is inside, or contains the location.
    Overlap,
    /// The mount is or is inside the location.
    Inside,
    /// The mount is the location.
    Exact,
}

/// One protected location and why it is protected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedLocation {
    /// The location, under its own name. If it is a symbolic link, it is
    /// also checked at its target.
    pub path: PathBuf,
    /// What it is, for messages: "envctl's state folder".
    pub what: String,
    pub matching: Match,
    /// Applies to `rw` mounts only.
    pub rw_only: bool,
    /// What to do instead, for messages.
    pub advice: Option<String>,
    /// A mount that is or is inside one of these is not affected.
    pub exceptions: Vec<PathBuf>,
}

impl ProtectedLocation {
    fn new(path: impl Into<PathBuf>, what: impl Into<String>, matching: Match) -> Self {
        Self {
            path: path.into(),
            what: what.into(),
            matching,
            rw_only: false,
            advice: None,
            exceptions: Vec::new(),
        }
    }
}

const ENGINE_FOLDERS: &[&str] = &[
    ".docker",
    ".colima",
    ".lima",
    ".orbstack",
    ".rd",
    ".local/share/containers",
    ".config/containers",
];
const MACOS_ENGINE_FOLDERS: &[&str] = &["Library/Containers/com.docker.docker"];

const LINUX_SYSTEM: &[&str] = &[
    "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/libx32", "/proc", "/root",
    "/run", "/sbin", "/sys", "/usr", "/var",
];
const MACOS_SYSTEM: &[&str] = &[
    "/System", "/Library", "/private", "/bin", "/sbin", "/usr", "/dev", "/cores",
];

/// Locations whose mounting is always refused. With no usable home folder
/// (see [`Inputs::home`]) the ones under it are left out; validation
/// refuses every bind mount in that case.
pub fn refused_locations(inputs: &Inputs) -> Vec<ProtectedLocation> {
    let mut out = Vec::new();
    let home = inputs.home();
    if let Some(home) = home {
        let mut l = ProtectedLocation::new(home, "the home folder", Match::Exact);
        l.advice = Some(
            "The home folder contains envctl's own state (its keys and approvals); \
             mount the folders that are needed instead"
                .into(),
        );
        out.push(l);
    }
    let own = [
        (&inputs.config_dir, "envctl's configuration folder"),
        (&inputs.state_dir, "envctl's state folder"),
        (&inputs.control_socket, "envctl's control socket"),
    ];
    for (path, what) in own {
        out.push(ProtectedLocation::new(path, what, Match::Overlap));
    }
    if let Some(path) = &inputs.engine_socket {
        out.push(ProtectedLocation::new(
            path,
            "the container engine socket",
            Match::Overlap,
        ));
    }
    if let Some(home) = home {
        let mut folders: Vec<&str> = ENGINE_FOLDERS.to_vec();
        if inputs.platform == Platform::MacOs {
            folders.extend(MACOS_ENGINE_FOLDERS);
        }
        for f in folders {
            out.push(ProtectedLocation::new(
                home.join(f),
                "a container engine folder (it holds sockets that start containers, and virtual machine keys)",
                Match::Overlap,
            ));
        }
    }
    if let Some(xdg) = &inputs.xdg_runtime_dir {
        out.push(ProtectedLocation::new(
            xdg.join("podman"),
            "a container engine folder (it holds sockets that start containers)",
            Match::Overlap,
        ));
    }
    {
        let mut l =
            ProtectedLocation::new(&inputs.env_file, "the environment file", Match::Overlap);
        l.rw_only = true;
        l.advice = Some(
            "A read-write mount would let the agent rewrite its own limits; \
             a read-only mount of it is allowed"
                .into(),
        );
        out.push(l);
    }
    out.push(ProtectedLocation::new(
        "/",
        "the filesystem root",
        Match::Exact,
    ));
    let (system, mut exceptions) = match inputs.platform {
        Platform::Linux => (LINUX_SYSTEM, vec![PathBuf::from("/run/media")]),
        Platform::MacOs => (MACOS_SYSTEM, Vec::new()),
    };
    if let Some(home) = home {
        exceptions.push(home.to_path_buf());
    }
    for s in system {
        let mut l = ProtectedLocation::new(*s, "a system path", Match::Inside);
        l.exceptions = exceptions.clone();
        out.push(l);
    }
    out
}

const CREDENTIAL_FOLDERS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".config/gcloud",
    ".kube",
    ".password-store",
    ".terraform.d",
    ".config/gh",
    ".config/op",
    ".claude",
];
const MACOS_CREDENTIAL_FOLDERS: &[&str] = &[
    "Library/Keychains",
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Chromium",
    "Library/Application Support/Firefox",
    "Library/Application Support/BraveSoftware",
    "Library/Application Support/Microsoft Edge",
    "Library/Safari",
    "Library/Cookies",
];
const LINUX_CREDENTIAL_FOLDERS: &[&str] = &[
    ".local/share/keyrings",
    ".config/google-chrome",
    ".config/chromium",
    ".mozilla",
    ".config/BraveSoftware",
    ".config/microsoft-edge",
];
const CREDENTIAL_FILES: &[&str] = &[
    ".netrc",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".gem/credentials",
    ".terraformrc",
    ".vault-token",
    ".claude.json",
    ".docker/config.json",
];

/// Credential locations under `home`: refused unless the mount is
/// `sensitive`.
pub fn credential_locations(platform: Platform, home: &Path) -> Vec<ProtectedLocation> {
    let platform_folders = match platform {
        Platform::Linux => LINUX_CREDENTIAL_FOLDERS,
        Platform::MacOs => MACOS_CREDENTIAL_FOLDERS,
    };
    let folders = CREDENTIAL_FOLDERS
        .iter()
        .chain(platform_folders)
        .map(|f| (f, "a credential folder"));
    let files = CREDENTIAL_FILES.iter().map(|f| (f, "a credential file"));
    folders
        .chain(files)
        .map(|(rel, what)| ProtectedLocation::new(home.join(rel), what, Match::Overlap))
        .collect()
}

//! The policy file the daemon writes: `allow = ["example.com", ...]`.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use envctl_egress::{Policy, Rule};
use serde::Deserialize;

/// Most entries a policy file may have.
pub const MAX_ALLOW_ENTRIES: usize = 1024;

/// Why a policy file was refused. Every message names the file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{file}: {message}")]
pub struct PolicyFileError {
    file: String,
    message: String,
}

impl PolicyFileError {
    fn new(file: &str, message: impl Into<String>) -> Self {
        Self {
            file: file.to_string(),
            message: message.into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    allow: Vec<String>,
}

/// Parse the text of a policy file. `file` is only used in messages.
pub fn parse_policy(file: &str, text: &str) -> Result<Policy, PolicyFileError> {
    let parsed: File =
        toml::from_str(text).map_err(|e| PolicyFileError::new(file, e.to_string()))?;
    if parsed.allow.len() > MAX_ALLOW_ENTRIES {
        return Err(PolicyFileError::new(
            file,
            format!(
                "allow has {} entries; at most {MAX_ALLOW_ENTRIES} are allowed",
                parsed.allow.len()
            ),
        ));
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut rules = Vec::with_capacity(parsed.allow.len());
    for (i, entry) in parsed.allow.iter().enumerate() {
        let rule = Rule::parse(entry)
            .map_err(|e| PolicyFileError::new(file, format!("allow[{i}]: {e}")))?;
        if let Some(first) = seen.insert(rule.to_string(), i) {
            return Err(PolicyFileError::new(
                file,
                format!("allow[{i}]: `{rule}` is a duplicate of allow[{first}]"),
            ));
        }
        rules.push(rule);
    }
    Ok(Policy::new(rules))
}

/// Read and parse a policy file.
pub fn load_policy(path: &Path) -> Result<Policy, PolicyFileError> {
    let name = path.display().to_string();
    let text = fs::read_to_string(path)
        .map_err(|e| PolicyFileError::new(&name, format!("cannot read the policy file: {e}")))?;
    parse_policy(&name, &text)
}

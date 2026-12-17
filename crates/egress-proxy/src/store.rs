//! The policy in force, replaceable while connections are open.

use std::path::Path;
use std::sync::{Arc, PoisonError, RwLock};

use envctl_egress::Policy;

use crate::policy_file::{PolicyFileError, load_policy};

/// Holds the current policy. Each connection takes a snapshot when it
/// starts and keeps it, whatever is reloaded afterwards.
#[derive(Debug)]
pub struct PolicyStore {
    current: RwLock<Arc<Policy>>,
}

impl PolicyStore {
    pub fn new(policy: Policy) -> Self {
        Self {
            current: RwLock::new(Arc::new(policy)),
        }
    }

    pub fn current(&self) -> Arc<Policy> {
        let guard = self.current.read().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(&guard)
    }

    /// Re-read the file. A valid file replaces the policy and its rule count
    /// is returned; an invalid one changes nothing.
    pub fn reload(&self, path: &Path) -> Result<usize, PolicyFileError> {
        let policy = load_policy(path)?;
        let rules = policy.rules().len();
        let mut guard = self.current.write().unwrap_or_else(PoisonError::into_inner);
        *guard = Arc::new(policy);
        Ok(rules)
    }
}

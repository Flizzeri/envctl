#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use egress_proxy::{PolicyStore, parse_policy};
use envctl_egress::Rule;

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A scratch directory under the system temp dir, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "egress-proxy-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rules(texts: &[&str]) -> Vec<Rule> {
    texts.iter().map(|t| Rule::parse(t).unwrap()).collect()
}

fn store(text: &str) -> PolicyStore {
    PolicyStore::new(parse_policy("initial", text).unwrap())
}

#[test]
fn a_valid_new_file_replaces_the_policy() {
    let dir = Scratch::new();
    let store = store(r#"allow = ["old.example.com"]"#);
    let path = dir.write(
        "p.toml",
        r#"allow = ["new.example.com", "git.example.com:22"]"#,
    );
    assert_eq!(store.reload(&path).unwrap(), 2);
    assert_eq!(
        store.current().rules(),
        rules(&["new.example.com", "git.example.com:22"]).as_slice()
    );
}

#[test]
fn a_connection_that_started_before_a_reload_keeps_its_policy() {
    let dir = Scratch::new();
    let store = store(r#"allow = ["old.example.com"]"#);
    let snapshot = store.current();
    store
        .reload(&dir.write("p.toml", r#"allow = ["new.example.com"]"#))
        .unwrap();
    assert_eq!(snapshot.rules(), rules(&["old.example.com"]).as_slice());
    assert_eq!(
        store.current().rules(),
        rules(&["new.example.com"]).as_slice()
    );
}

#[test]
fn an_invalid_file_leaves_the_old_policy_in_place() {
    let dir = Scratch::new();
    let store = store(r#"allow = ["old.example.com"]"#);
    for (name, text) in [
        ("bad-rule.toml", r#"allow = ["*.example.com"]"#),
        ("toml.toml", "allow = ["),
        ("unknown.toml", "allow = []\nextra = 1"),
    ] {
        let path = dir.write(name, text);
        let e = store.reload(&path).unwrap_err().to_string();
        assert!(e.contains(name), "{e}");
        assert_eq!(
            store.current().rules(),
            rules(&["old.example.com"]).as_slice(),
            "{name}"
        );
    }
}

#[test]
fn a_missing_file_leaves_the_old_policy_in_place() {
    let dir = Scratch::new();
    let store = store(r#"allow = ["old.example.com"]"#);
    let path = dir.0.join("gone.toml");
    let e = store.reload(&path).unwrap_err().to_string();
    assert!(e.contains("gone.toml"), "{e}");
    assert_eq!(
        store.current().rules(),
        rules(&["old.example.com"]).as_slice()
    );
}

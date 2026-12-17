#![allow(clippy::unwrap_used, clippy::expect_used)]

use egress_proxy::{MAX_ALLOW_ENTRIES, parse_policy};
use envctl_egress::Rule;

const FILE: &str = "/etc/envctl/policy.toml";

fn error(text: &str) -> String {
    match parse_policy(FILE, text) {
        Ok(p) => panic!("should be refused, parsed {:?}", p.rules()),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_valid_file_with_all_three_rule_forms() {
    let policy = parse_policy(
        FILE,
        r#"allow = ["api.anthropic.com", "github.com:22", "http://deb.debian.org"]"#,
    )
    .unwrap();
    let expected: Vec<Rule> = [
        "api.anthropic.com",
        "github.com:22",
        "http://deb.debian.org",
    ]
    .iter()
    .map(|r| Rule::parse(r).unwrap())
    .collect();
    assert_eq!(policy.rules(), expected.as_slice());
}

#[test]
fn an_empty_allow_list_is_valid_and_refuses_everything() {
    let policy = parse_policy(FILE, "allow = []").unwrap();
    assert!(policy.rules().is_empty());
    assert!(policy.connect("example.com:443").is_err());
}

#[test]
fn a_missing_allow_is_refused() {
    let message = error("");
    assert!(message.starts_with(FILE), "{message}");
    assert!(message.contains("allow"), "{message}");
}

#[test]
fn an_unknown_key_is_refused() {
    let message = error("allow = []\nextra = 1\n");
    assert!(message.starts_with(FILE), "{message}");
    assert!(message.contains("extra"), "{message}");
}

#[test]
fn a_bad_entry_is_named_with_its_reason() {
    let message = error(r#"allow = ["ok.example.com", "*.example.com"]"#);
    assert!(message.starts_with(FILE), "{message}");
    assert!(message.contains("allow[1]"), "{message}");
    assert!(message.contains("wildcards are not supported"), "{message}");
}

#[test]
fn a_duplicate_is_refused() {
    let message = error(r#"allow = ["a.example.com", "b.example.com", "a.example.com"]"#);
    assert!(message.starts_with(FILE), "{message}");
    assert!(message.contains("allow[2]"), "{message}");
    assert!(message.contains("duplicate"), "{message}");
    assert!(message.contains("allow[0]"), "{message}");
}

#[test]
fn more_than_1024_entries_is_refused_and_1024_is_not() {
    assert_eq!(MAX_ALLOW_ENTRIES, 1024);
    let list = |n: usize| {
        let items: Vec<String> = (0..n).map(|i| format!("\"h{i}.example.com\"")).collect();
        format!("allow = [{}]", items.join(", "))
    };
    assert_eq!(parse_policy(FILE, &list(1024)).unwrap().rules().len(), 1024);
    let message = error(&list(1025));
    assert!(message.starts_with(FILE), "{message}");
    assert!(message.contains("1024"), "{message}");
}

#[test]
fn malformed_toml_is_refused_with_its_line() {
    let message = error("allow = [\n\"a.example.com\"\n");
    assert!(message.starts_with(FILE), "{message}");
    assert!(message.contains("line"), "{message}");
}

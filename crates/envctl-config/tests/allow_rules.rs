#![allow(clippy::unwrap_used, clippy::expect_used)]

use envctl_config::{ConfigError, parse};
use envctl_egress::{Host, Rule};

fn refused(input: &str) -> Vec<ConfigError> {
    parse(input)
        .expect_err("should be refused")
        .errors()
        .to_vec()
}

fn file(allow: &[&str]) -> String {
    let list = allow
        .iter()
        .map(|a| format!("\"{a}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!("envctl = 1\nname = \"x\"\n[network]\nallow = [{list}]\n")
}

#[test]
fn each_refused_rule_family_is_reported_at_its_entry() {
    let cases = [
        ("127.0.0.1", "IP addresses are never allowed"),
        ("[::1]:22", "IP addresses are never allowed"),
        ("*.example.com", "wildcards are not supported"),
        ("Example.com", "uppercase"),
        ("example.com:443", "port 443 is the default"),
        ("https://example.com", "HTTPS is the default"),
        ("http://example.com/x", "no path"),
        ("localhost", "single label"),
        ("example.1com", "starts with a digit"),
    ];
    for (bad, reason) in cases {
        let input = file(&["ok.example.com", bad]);
        let errs = refused(&input);
        assert_eq!(errs.len(), 1, "{bad}: {errs:?}");
        assert_eq!(errs[0].path(), "network.allow[1]", "{bad}");
        assert!(
            errs[0].message().contains(reason),
            "{bad}: message {:?} does not contain {reason:?}",
            errs[0].message()
        );
        let position = errs[0].position().expect("an entry has a position");
        assert_eq!(position.line, 4, "{bad}");
        assert!(position.column > 1, "{bad}");
    }
}

#[test]
fn every_bad_entry_is_reported_in_one_pass() {
    let errs = refused(&file(&[
        "*.example.com",
        "ok.example.com",
        "example.com:443",
    ]));
    let paths: Vec<&str> = errs.iter().map(ConfigError::path).collect();
    assert_eq!(paths, ["network.allow[0]", "network.allow[2]"]);
}

#[test]
fn rule_errors_and_duplicates_are_reported_together() {
    let errs = refused(&file(&["a.com", "a.com", "*.b.com"]));
    let paths: Vec<&str> = errs.iter().map(ConfigError::path).collect();
    assert_eq!(paths, ["network.allow[1]", "network.allow[2]"]);
    assert!(errs[0].message().contains("duplicate"));
}

#[test]
fn readme_example_parses() {
    let readme = include_str!("../../../README.md");
    let start = readme.find("```toml\n").expect("README has a toml example") + "```toml\n".len();
    let end = start + readme[start..].find("```").unwrap();
    if let Err(e) = parse(&readme[start..end]) {
        panic!("README example refused:\n{e}");
    }
}

#[test]
fn valid_entries_of_all_three_forms_come_back_as_rules() {
    let env = parse(&file(&[
        "example.com",
        "git.example.com:22",
        "http://dl.example.org",
    ]))
    .unwrap();
    let host = |h: &str| Host::parse(h).unwrap();
    assert_eq!(
        env.network.allow,
        vec![
            Rule::Https {
                host: host("example.com")
            },
            Rule::Tunnel {
                host: host("git.example.com"),
                port: 22
            },
            Rule::Http {
                host: host("dl.example.org")
            },
        ]
    );
}

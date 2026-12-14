#![allow(clippy::unwrap_used, clippy::expect_used)]

use envctl_config::{ConfigErrors, parse};

fn only_error(input: &str) -> envctl_config::ConfigError {
    let errs: ConfigErrors = parse(input).expect_err("should be refused");
    assert_eq!(errs.errors().len(), 1, "expected one error, got: {errs}");
    errs.errors()[0].clone()
}

#[test]
fn missing_version_is_refused_and_says_what_is_needed() {
    let e = only_error("name = \"x\"\n");
    assert_eq!(e.path(), "envctl");
    assert!(e.message().contains("envctl = 1"), "{e}");
}

#[test]
fn bad_versions_are_refused() {
    for bad in ["0", "-1", "\"1\"", "1.0"] {
        let e = only_error(&format!("envctl = {bad}\nname = \"x\"\n"));
        assert_eq!(e.path(), "envctl", "{bad}");
        assert!(e.message().contains("positive integer"), "{bad}: {e}");
        assert_eq!(e.position().map(|p| p.line), Some(1), "{bad}");
    }
}

#[test]
fn newer_version_is_refused_and_names_supported_versions() {
    let e = only_error("envctl = 2\nname = \"x\"\n");
    assert_eq!(e.path(), "envctl");
    assert!(e.message().contains("newer envctl"), "{e}");
    assert!(e.message().contains("version 1"), "{e}");
}

#[test]
fn version_error_is_not_masked_by_unknown_keys() {
    let e = only_error("envctl = 2\nbogus = 1\n[network]\nzzz = 1\n");
    assert_eq!(e.path(), "envctl");
    let e = only_error("bogus = 1\n");
    assert_eq!(e.path(), "envctl");
}

#[test]
fn input_over_64_kib_is_refused_before_parsing() {
    // Not even valid TOML: the size check must come first.
    let input = "=".repeat(64 * 1024 + 1);
    let e = only_error(&input);
    assert_eq!(e.path(), "document");
    assert!(e.message().contains("64 KiB"), "{e}");
}

#[test]
fn input_of_exactly_64_kib_is_not_refused_for_size() {
    let mut input = String::from("envctl = 1\nname = \"x\"\n# ");
    input.push_str(&"a".repeat(64 * 1024 - input.len()));
    assert_eq!(input.len(), 64 * 1024);
    assert!(parse(&input).is_ok());
}

#[test]
fn toml_syntax_error_is_one_error_with_position() {
    let e = only_error("envctl = 1\nname = \n");
    assert_eq!(e.path(), "document");
    assert_eq!(e.position().map(|p| p.line), Some(2));
}

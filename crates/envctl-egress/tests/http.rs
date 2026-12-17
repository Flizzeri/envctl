#![allow(clippy::unwrap_used, clippy::expect_used)]

use envctl_egress::{Host, Policy, Rule, Target};

fn policy(rules: &[&str]) -> Policy {
    Policy::new(rules.iter().map(|r| Rule::parse(r).unwrap()))
}

fn p() -> Policy {
    policy(&["http://example.com", "other.org", "other.org:22"])
}

fn refusal(target: &str, host: Option<&str>) -> String {
    match p().http(target, host) {
        Ok(t) => panic!("{target:?} / {host:?} should be refused, allowed as {t:?}"),
        Err(e) => e.to_string(),
    }
}

fn example80() -> Target {
    Target {
        host: Host::parse("example.com").unwrap(),
        port: 80,
    }
}

#[test]
fn allowed_requests() {
    let ok = [
        ("http://example.com/", Some("example.com")),
        ("http://example.com/a/b?x=1&y=2", Some("example.com")),
        ("http://example.com:80/", Some("example.com")),
        ("http://example.com/", Some("example.com:80")),
        ("http://example.com:80/x", Some("example.com:80")),
        ("HTTP://EXAMPLE.COM/x", Some("example.com")),
        ("http://example.com/x", Some("EXAMPLE.com")),
        ("hTTp://Example.Com:80/x", Some("Example.COM:80")),
        ("http://example.com/?q", Some("example.com")),
    ];
    for (target, host) in ok {
        assert_eq!(
            p().http(target, host).unwrap(),
            example80(),
            "{target} {host:?}"
        );
    }
}

#[test]
fn only_http_rules_match() {
    // `other.org` has Https and Tunnel rules but no Http rule.
    assert_eq!(
        refusal("http://other.org/", Some("other.org")),
        "http://other.org is not on the allow-list"
    );
    // No subdomains.
    assert_eq!(
        refusal("http://a.example.com/", Some("a.example.com")),
        "http://a.example.com is not on the allow-list"
    );
    assert_eq!(
        refusal("http://notexample.com/", Some("notexample.com")),
        "http://notexample.com is not on the allow-list"
    );
}

#[test]
fn refused_request_targets() {
    let host = Some("example.com");
    let absolute = "the request target must be absolute-form, `http://host/path`; plain HTTP through the proxy needs the full URL";
    let cases: &[(&str, &str)] = &[
        ("/path", absolute),
        ("example.com/path", absolute),
        ("example.com:80", absolute),
        ("*", absolute),
        ("", absolute),
        (
            "https://example.com/",
            "the scheme `https` is not allowed; only `http` is forwarded (use CONNECT for HTTPS)",
        ),
        (
            "ftp://example.com/",
            "the scheme `ftp` is not allowed; only `http` is forwarded (use CONNECT for HTTPS)",
        ),
        (
            "HTTPS://example.com/",
            "the scheme `https` is not allowed; only `http` is forwarded (use CONNECT for HTTPS)",
        ),
        (
            "http://user@example.com/",
            "`@` is not allowed in the request URL; remove the user name",
        ),
        (
            "http://user:pw@example.com/",
            "`@` is not allowed in the request URL; remove the user name",
        ),
        (
            "http://example.com/a@b",
            "`@` is not allowed in the request URL; remove the user name",
        ),
        (
            "http://example.com/?mail=a@b",
            "`@` is not allowed in the request URL; remove the user name",
        ),
        (
            "http://example.com/#frag",
            "`#` is not allowed in the request URL; remove the fragment",
        ),
        (
            "http://example.com/a?b#c",
            "`#` is not allowed in the request URL; remove the fragment",
        ),
        (
            "http://example.com:8080/",
            "port `8080` is not allowed; plain HTTP goes to port 80 only",
        ),
        (
            "http://example.com:443/",
            "port `443` is not allowed; plain HTTP goes to port 80 only",
        ),
        (
            "http://example.com:0080/",
            "port `0080` is not valid; write plain decimal digits, with no sign, leading zeros or range",
        ),
        (
            "http://example.com:/",
            "the port after `:` is empty; write the host alone or follow it with a port",
        ),
        (
            "http://example.com",
            "the request URL has an empty path; write at least `/`",
        ),
        (
            "http://example.com:80",
            "the request URL has an empty path; write at least `/`",
        ),
        (
            "http://example.com?x=1",
            "the request URL has an empty path; write at least `/`",
        ),
        (
            "http://127.0.0.1/",
            "IP addresses are never allowed; name the host",
        ),
        (
            "http://[::1]/",
            "IP addresses are never allowed; name the host",
        ),
        (
            "http://[::1]:80/",
            "IP addresses are never allowed; name the host",
        ),
        (
            "http://10.1/",
            "IP addresses are never allowed; name the host",
        ),
        (
            "http://localhost/",
            "the host has a single label; write a name with at least two labels, such as `example.com`",
        ),
        (
            "http://app.localhost/",
            "names under `localhost` refer to this machine or the local network, which the proxy never reaches",
        ),
        (
            "http:///path",
            "the host is empty; name the host, such as `example.com`",
        ),
    ];
    for (target, expected) in cases {
        assert_eq!(&refusal(target, host), expected, "target {target:?}");
    }
}

#[test]
fn the_host_header_is_required_and_must_match() {
    assert_eq!(
        refusal("http://example.com/", None),
        "the request has no `Host` header; send one naming the same host as the URL"
    );
    let mismatch = |header: &str| {
        format!(
            "the `Host` header `{header}` does not match the URL host `example.com`; they must name the same host"
        )
    };
    for header in [
        "other.org",
        "example.com:8080",
        "example.com:443",
        "example.com:",
        "example.com.",
        "a.example.com",
        "example.com:0080",
        "",
        " example.com",
        "127.0.0.1",
        "[::1]",
    ] {
        assert_eq!(
            refusal("http://example.com/", Some(header)),
            mismatch(header),
            "header {header:?}"
        );
    }
}

#[test]
fn a_request_for_an_unlisted_host_with_a_bad_header_is_refused() {
    assert!(p().http("http://nope.org/", Some("example.com")).is_err());
    assert!(p().http("http://nope.org/", None).is_err());
}

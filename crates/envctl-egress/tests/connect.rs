#![allow(clippy::unwrap_used, clippy::expect_used)]

use envctl_egress::{Host, Policy, Rule, Target};

fn policy(rules: &[&str]) -> Policy {
    Policy::new(rules.iter().map(|r| Rule::parse(r).unwrap()))
}

fn target(host: &str, port: u16) -> Target {
    Target {
        host: Host::parse(host).unwrap(),
        port,
    }
}

fn refusal(p: &Policy, authority: &str) -> String {
    match p.connect(authority) {
        Ok(t) => panic!("{authority:?} should be refused, allowed as {t:?}"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn https_rule_allows_port_443_only() {
    let p = policy(&["example.com"]);
    assert_eq!(
        p.connect("example.com:443").unwrap(),
        target("example.com", 443)
    );
    assert_eq!(
        refusal(&p, "example.com:8080"),
        "example.com:8080 is not on the allow-list"
    );
    assert_eq!(
        refusal(&p, "example.com:22"),
        "example.com:22 is not on the allow-list"
    );
}

#[test]
fn tunnel_rule_allows_exactly_its_port() {
    let p = policy(&["example.com:22"]);
    assert_eq!(
        p.connect("example.com:22").unwrap(),
        target("example.com", 22)
    );
    assert_eq!(
        refusal(&p, "example.com:443"),
        "example.com:443 is not on the allow-list"
    );
    assert_eq!(
        refusal(&p, "example.com:2222"),
        "example.com:2222 is not on the allow-list"
    );
}

#[test]
fn rules_combine_for_one_host() {
    let p = policy(&["example.com", "example.com:22", "other.org:9418"]);
    assert!(p.connect("example.com:443").is_ok());
    assert!(p.connect("example.com:22").is_ok());
    assert!(p.connect("other.org:9418").is_ok());
    assert!(p.connect("other.org:443").is_err());
}

#[test]
fn matching_is_exact_with_no_subdomains() {
    let p = policy(&["example.com"]);
    assert_eq!(
        refusal(&p, "a.example.com:443"),
        "a.example.com:443 is not on the allow-list"
    );
    assert_eq!(
        refusal(&p, "badexample.com:443"),
        "badexample.com:443 is not on the allow-list"
    );
    let p = policy(&["a.example.com"]);
    assert!(p.connect("example.com:443").is_err());
}

#[test]
fn the_host_is_compared_case_insensitively() {
    let p = policy(&["example.com"]);
    assert_eq!(
        p.connect("EXAMPLE.Com:443").unwrap(),
        target("example.com", 443)
    );
}

#[test]
fn an_http_rule_never_allows_connect() {
    let p = policy(&["http://example.com"]);
    for authority in ["example.com:80", "example.com:443", "example.com:22"] {
        assert!(p.connect(authority).is_err(), "{authority}");
    }
    let message = "example.com has only an `http://` rule, which allows plain HTTP to port 80, not a CONNECT tunnel";
    for authority in ["example.com:80", "example.com:443", "EXAMPLE.com:22"] {
        assert_eq!(refusal(&p, authority), message, "{authority}");
    }
    // Other hosts are unaffected.
    assert_eq!(
        refusal(&p, "other.org:80"),
        "other.org:80 is not on the allow-list"
    );
}

#[test]
fn the_http_only_message_is_not_used_when_the_host_has_other_rules() {
    let p = policy(&["http://example.com", "example.com:22"]);
    assert_eq!(
        refusal(&p, "example.com:443"),
        "example.com:443 is not on the allow-list"
    );
}

#[test]
fn a_host_that_resolvers_read_as_an_ip_gets_the_host_refusal() {
    let p = policy(&[]);
    assert_eq!(
        refusal(&p, "1.0x7f:443"),
        "the last label `0x7f` starts with a digit; a host name ends in a top-level domain, which starts with a letter. Resolvers read names like this as IP addresses"
    );
}

#[test]
fn an_empty_policy_allows_nothing() {
    let p = policy(&[]);
    assert_eq!(
        refusal(&p, "example.com:443"),
        "example.com:443 is not on the allow-list"
    );
}

#[test]
fn malformed_authorities_are_refused() {
    let p = policy(&["example.com", "example.com:22"]);
    let ip = "IP addresses are never allowed; name the host";
    let port_chars =
        "is not valid; write plain decimal digits, with no sign, leading zeros or range";
    let cases: Vec<(&str, String)> = vec![
        (
            "example.com",
            "the CONNECT target has no port; write `host:port`".into(),
        ),
        ("", "the CONNECT target has no port; write `host:port`".into()),
        (
            ":443",
            "the host is empty; name the host, such as `example.com`".into(),
        ),
        (
            "example.com:",
            "the port after `:` is empty; write the host alone or follow it with a port".into(),
        ),
        ("example.com:0", "port 0 is not valid; ports run from 1 to 65535".into()),
        (
            "example.com:65536",
            "port `65536` is above 65535; ports run from 1 to 65535".into(),
        ),
        ("example.com:+443", format!("port `+443` {port_chars}")),
        ("example.com:0443", format!("port `0443` {port_chars}")),
        ("example.com:22-23", format!("port `22-23` {port_chars}")),
        ("127.0.0.1:443", ip.into()),
        ("10.1:443", ip.into()),
        ("[::1]:443", ip.into()),
        ("[2001:db8::1]:22", ip.into()),
        ("::1", ip.into()),
        ("2001:db8::1", ip.into()),
        (
            "*.example.com:443",
            "wildcards are not supported; name each host".into(),
        ),
        (
            "localhost:443",
            "the host has a single label; write a name with at least two labels, such as `example.com`".into(),
        ),
        (
            "app.localhost:443",
            "names under `localhost` refer to this machine or the local network, which the proxy never reaches".into(),
        ),
        (
            "exämple.com:443",
            "the host contains non-ASCII characters; write the name in its `xn--` form".into(),
        ),
        (
            "example.com.:443",
            "the host ends with `.`; remove the trailing dot".into(),
        ),
        (
            "user@example.com:443",
            "the host contains `@`, which is not allowed; use only lowercase letters, digits, `-` and `.`".into(),
        ),
    ];
    for (authority, expected) in cases {
        assert_eq!(refusal(&p, authority), expected, "authority {authority:?}");
    }
}

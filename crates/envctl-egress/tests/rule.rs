#![allow(clippy::unwrap_used, clippy::expect_used)]

use envctl_egress::{Host, Rule};

const IP_MSG: &str = "IP addresses are never allowed; name the host";

const DIGIT_0X7F: &str = "the last label `0x7f` starts with a digit; a host name ends in a top-level domain, which starts with a letter. Resolvers read names like this as IP addresses";
const DIGIT_9: &str = "the last label `9` starts with a digit; a host name ends in a top-level domain, which starts with a letter. Resolvers read names like this as IP addresses";
const DIGIT_1: &str = "the last label `1` starts with a digit; a host name ends in a top-level domain, which starts with a letter. Resolvers read names like this as IP addresses";
const DIGIT_0177: &str = "the last label `0177` starts with a digit; a host name ends in a top-level domain, which starts with a letter. Resolvers read names like this as IP addresses";

fn refusal(input: &str) -> String {
    match Rule::parse(input) {
        Ok(rule) => panic!("{input:?} should be refused, parsed as {rule:?}"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn valid_rules_parse_and_display_round_trips() {
    for text in [
        "example.com",
        "api.example.com",
        "a-b.example.co.uk",
        "xn--nxasmq6b.example",
        "example.com:22",
        "example.com:1",
        "example.com:65535",
        "example.com:80",
        "http://example.com",
        "http://deep.sub.example.org",
        "local.example.com",
        "localhost.example.com",
        "1.example.com",
        "example.c0m",
        "a1.example.com",
        "1a.example.com",
    ] {
        let rule = Rule::parse(text).unwrap_or_else(|e| panic!("{text:?} refused: {e}"));
        assert_eq!(rule.to_string(), text);
    }
}

#[test]
fn the_three_forms_have_the_expected_shape() {
    let host = Host::parse("example.com").unwrap();
    assert_eq!(
        Rule::parse("example.com").unwrap(),
        Rule::Https { host: host.clone() }
    );
    assert_eq!(
        Rule::parse("example.com:22").unwrap(),
        Rule::Tunnel {
            host: host.clone(),
            port: 22
        }
    );
    assert_eq!(
        Rule::parse("http://example.com").unwrap(),
        Rule::Http { host }
    );
}

#[test]
fn refused_rules_get_their_own_message() {
    let cases: &[(&str, &str)] = &[
        // IP addresses in any form
        ("127.0.0.1", IP_MSG),
        ("127.0.0.1:22", IP_MSG),
        ("10.1", IP_MSG),
        ("10.1:22", IP_MSG),
        ("2130706433", IP_MSG),
        ("a.b.1", DIGIT_1),
        ("::1", IP_MSG),
        ("2001:db8::1", IP_MSG),
        ("[::1]", IP_MSG),
        ("[::1]:22", IP_MSG),
        ("http://127.0.0.1", IP_MSG),
        ("http://[::1]", IP_MSG),
        ("http://10.1", IP_MSG),
        // last label starting with a digit: resolvers read it as an IPv4 address
        ("1.0x7f", DIGIT_0X7F),
        ("a.0177", DIGIT_0177),
        ("a.b.0x7f", DIGIT_0X7F),
        ("a.b.0x7f:22", DIGIT_0X7F),
        ("http://a.b.0x7f", DIGIT_0X7F),
        (
            "example.1com",
            "the last label `1com` starts with a digit; a host name ends in a top-level domain, which starts with a letter. Resolvers read names like this as IP addresses",
        ),
        ("example.9", DIGIT_9),
        // wildcards
        (
            "*.example.com",
            "wildcards are not supported; name each host",
        ),
        (
            "*.example.com:22",
            "wildcards are not supported; name each host",
        ),
        (
            "http://*.example.com",
            "wildcards are not supported; name each host",
        ),
        ("*", "wildcards are not supported; name each host"),
        // uppercase and non-ASCII
        (
            "Example.com",
            "the host contains uppercase letters; write the name in lowercase",
        ),
        (
            "HTTP://example.com",
            "the host contains uppercase letters; write the name in lowercase",
        ),
        (
            "http://Example.com",
            "the host contains uppercase letters; write the name in lowercase",
        ),
        (
            "exämple.com",
            "the host contains non-ASCII characters; write the name in its `xn--` form",
        ),
        (
            "http://exämple.com",
            "the host contains non-ASCII characters; write the name in its `xn--` form",
        ),
        // ports
        (
            "example.com:443",
            "write `example.com`, port 443 is the default",
        ),
        (
            "example.com:0",
            "port 0 is not valid; ports run from 1 to 65535",
        ),
        (
            "example.com:65536",
            "port `65536` is above 65535; ports run from 1 to 65535",
        ),
        (
            "example.com:99999999999999",
            "port `99999999999999` is above 65535; ports run from 1 to 65535",
        ),
        (
            "example.com:+22",
            "port `+22` is not valid; write plain decimal digits, with no sign, leading zeros or range",
        ),
        (
            "example.com:022",
            "port `022` is not valid; write plain decimal digits, with no sign, leading zeros or range",
        ),
        (
            "example.com:00",
            "port `00` is not valid; write plain decimal digits, with no sign, leading zeros or range",
        ),
        (
            "example.com:22-23",
            "port `22-23` is not valid; write plain decimal digits, with no sign, leading zeros or range",
        ),
        (
            "example.com:-22",
            "port `-22` is not valid; write plain decimal digits, with no sign, leading zeros or range",
        ),
        (
            "example.com:ssh",
            "port `ssh` is not valid; write plain decimal digits, with no sign, leading zeros or range",
        ),
        (
            "example.com:",
            "the port after `:` is empty; write the host alone or follow it with a port",
        ),
        // schemes
        (
            "https://example.com",
            "write `example.com`, not `https://example.com`: HTTPS is the default",
        ),
        (
            "ftp://example.com",
            "the scheme `ftp://` is not supported; write `host`, `host:port` or `http://host`",
        ),
        (
            "ssh://example.com",
            "the scheme `ssh://` is not supported; write `host`, `host:port` or `http://host`",
        ),
        // http:// rules
        (
            "http://example.com:80",
            "`http://` rules allow port 80 only and take no port; remove the port",
        ),
        (
            "http://example.com:8080",
            "`http://` rules allow port 80 only and take no port; remove the port",
        ),
        (
            "http://example.com/",
            "`http://` rules take no path, not even `/`; write `http://example.com`",
        ),
        (
            "http://example.com/a/b",
            "`http://` rules take no path, not even `/`; write `http://example.com`",
        ),
        (
            "http://example.com?x=1",
            "`http://` rules take no query; write `http://example.com`",
        ),
        (
            "http://example.com#top",
            "`http://` rules take no fragment; write `http://example.com`",
        ),
        (
            "http://user@example.com",
            "`http://` rules take no user name; write `http://example.com`",
        ),
        (
            "http://user:pw@example.com",
            "`http://` rules take no user name; write `http://example.com`",
        ),
        // host grammar
        (
            "",
            "the host is empty; name the host, such as `example.com`",
        ),
        (
            "http://",
            "the host is empty; name the host, such as `example.com`",
        ),
        (
            "localhost",
            "the host has a single label; write a name with at least two labels, such as `example.com`",
        ),
        (
            "intranet",
            "the host has a single label; write a name with at least two labels, such as `example.com`",
        ),
        (
            "localhost:22",
            "the host has a single label; write a name with at least two labels, such as `example.com`",
        ),
        (
            "app.localhost",
            "names under `localhost` refer to this machine or the local network, which the proxy never reaches",
        ),
        (
            "a.b.localhost:22",
            "names under `localhost` refer to this machine or the local network, which the proxy never reaches",
        ),
        (
            "printer.local",
            "names under `local` refer to this machine or the local network, which the proxy never reaches",
        ),
        (
            "http://printer.local",
            "names under `local` refer to this machine or the local network, which the proxy never reaches",
        ),
        (
            "example.com.",
            "the host ends with `.`; remove the trailing dot",
        ),
        (
            "example..com",
            "the host has an empty label; separate labels with single dots",
        ),
        (
            ".example.com",
            "the host has an empty label; separate labels with single dots",
        ),
        (
            "-a.example.com",
            "the label `-a` starts or ends with `-`; labels must not",
        ),
        (
            "a-.example.com",
            "the label `a-` starts or ends with `-`; labels must not",
        ),
        (
            "example.com-",
            "the label `com-` starts or ends with `-`; labels must not",
        ),
        (
            "under_score.example.com",
            "the host contains `_`, which is not allowed; use only lowercase letters, digits, `-` and `.`",
        ),
        (
            "exa mple.com",
            "the host contains ` `, which is not allowed; use only lowercase letters, digits, `-` and `.`",
        ),
        (
            "example.com/path",
            "the host contains `/`, which is not allowed; use only lowercase letters, digits, `-` and `.`",
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(&refusal(input), expected, "input {input:?}");
    }
}

#[test]
fn label_length_boundaries() {
    let l63 = "a".repeat(63);
    let l64 = "a".repeat(64);
    assert!(Rule::parse(&format!("{l63}.com")).is_ok());
    assert_eq!(
        refusal(&format!("{l64}.com")),
        "a label is 64 characters long; labels are at most 63"
    );
}

#[test]
fn total_length_boundaries() {
    // 63 + 1 + 63 + 1 + 63 + 1 + 61 = 253
    let ok = [
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(61),
    ]
    .join(".");
    assert_eq!(ok.len(), 253);
    assert!(Rule::parse(&ok).is_ok());
    let long = format!("{ok}d");
    assert_eq!(long.len(), 254);
    assert_eq!(
        refusal(&long),
        "the host is 254 characters long; at most 253 are allowed"
    );
}

#[test]
fn host_parse_uses_the_same_grammar() {
    assert_eq!(Host::parse("example.com").unwrap().as_str(), "example.com");
    assert_eq!(
        Host::parse("Example.com").unwrap_err().to_string(),
        "the host contains uppercase letters; write the name in lowercase"
    );
    assert_eq!(Host::parse("1.2.3.4").unwrap_err().to_string(), IP_MSG);
    assert_eq!(Host::parse("[::1]").unwrap_err().to_string(), IP_MSG);
    assert_eq!(Host::parse("::1").unwrap_err().to_string(), IP_MSG);
    assert_eq!(
        Host::parse("example.com:22").unwrap_err().to_string(),
        "the host contains `:`, which is not allowed; use only lowercase letters, digits, `-` and `.`"
    );
}

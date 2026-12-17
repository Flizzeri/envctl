#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use clap::Parser;
use egress_proxy::Args;
use envctl_egress::Limits;

fn parse(extra: &[&str]) -> Result<Args, clap::Error> {
    let mut argv = vec![
        "egress-proxy",
        "--listen",
        "127.0.0.1:3128",
        "--policy",
        "/p.toml",
    ];
    argv.extend_from_slice(extra);
    Args::try_parse_from(argv)
}

fn refused(argv: &[&str]) -> clap::Error {
    match Args::try_parse_from(argv) {
        Ok(a) => panic!("should be refused, parsed {a:?}"),
        Err(e) => e,
    }
}

#[test]
fn defaults() {
    let args = parse(&[]).unwrap();
    assert_eq!(args.listen, "127.0.0.1:3128".parse().unwrap());
    assert_eq!(args.policy.to_str(), Some("/p.toml"));
    assert_eq!(args.max_connections, 256);
    assert_eq!(
        args.limits(),
        Limits {
            head: Duration::from_secs(10),
            idle: Duration::from_secs(300),
        }
    );
    assert_eq!(args.dial_timeout(), Duration::from_secs(10));
}

#[test]
fn explicit_values() {
    let args = parse(&[
        "--max-connections",
        "65535",
        "--head-timeout",
        "1",
        "--idle-timeout",
        "60",
        "--dial-timeout",
        "3",
    ])
    .unwrap();
    assert_eq!(args.max_connections, 65535);
    assert_eq!(args.limits().head, Duration::from_secs(1));
    assert_eq!(args.limits().idle, Duration::from_secs(60));
    assert_eq!(args.dial_timeout(), Duration::from_secs(3));
}

#[test]
fn zero_timeouts_are_refused_with_exit_code_2() {
    for flag in ["--head-timeout", "--idle-timeout", "--dial-timeout"] {
        let e = parse(&[flag, "0"]).unwrap_err();
        assert_eq!(e.exit_code(), 2, "{flag}");
        assert!(e.to_string().contains(flag), "{flag}: {e}");
    }
}

#[test]
fn max_connections_must_be_1_to_65535() {
    for bad in ["0", "65536", "many"] {
        let e = parse(&["--max-connections", bad]).unwrap_err();
        assert_eq!(e.exit_code(), 2, "{bad}");
        assert!(e.to_string().contains("--max-connections"), "{bad}: {e}");
    }
}

#[test]
fn a_negative_max_connections_is_refused() {
    assert_eq!(
        parse(&["--max-connections", "-1"]).unwrap_err().exit_code(),
        2
    );
}

#[test]
fn listen_and_policy_are_required() {
    let e = refused(&["egress-proxy", "--policy", "/p.toml"]);
    assert_eq!(e.exit_code(), 2);
    assert!(e.to_string().contains("--listen"), "{e}");
    let e = refused(&["egress-proxy", "--listen", "127.0.0.1:3128"]);
    assert_eq!(e.exit_code(), 2);
    assert!(e.to_string().contains("--policy"), "{e}");
}

#[test]
fn a_listen_address_must_be_addr_and_port() {
    let e = refused(&[
        "egress-proxy",
        "--listen",
        "localhost",
        "--policy",
        "/p.toml",
    ]);
    assert_eq!(e.exit_code(), 2);
    assert!(e.to_string().contains("--listen"), "{e}");
}

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::time::Duration;

use egress_proxy::{
    accept_error_line, connection_line, now_ms, reload_failed_line, reload_line, start_line,
};
use envctl_egress::{Ended, Host, Outcome, Target, Transfer};
use serde_json::Value;

fn client() -> std::net::SocketAddr {
    "192.0.2.7:51000".parse().unwrap()
}

/// Parse a line as one JSON object; return it and its sorted keys.
fn object(line: &str) -> (serde_json::Map<String, Value>, Vec<String>) {
    assert!(!line.contains('\n'), "one line: {line:?}");
    let Value::Object(map) = serde_json::from_str::<Value>(line).unwrap() else {
        panic!("not an object: {line}");
    };
    let keys: BTreeSet<String> = map.keys().cloned().collect();
    (map, keys.into_iter().collect())
}

fn transfer(ended: Ended) -> Transfer {
    Transfer {
        target: Target {
            host: Host::parse("example.com").unwrap(),
            port: 443,
        },
        address: "93.184.216.34:443".parse().unwrap(),
        to_upstream: 5,
        to_client: 7,
        ended,
    }
}

#[test]
fn a_refused_connection() {
    let outcome = Outcome::Refused {
        method: "CONNECT".into(),
        target: "evil.example:443".into(),
        status: 403,
        reason: "evil.example:443 is not on the allow-list".into(),
    };
    let line = connection_line(
        1_700_000_000_123,
        client(),
        &outcome,
        Duration::from_millis(42),
    );
    let (o, keys) = object(&line);
    assert_eq!(
        keys,
        [
            "client",
            "duration_ms",
            "event",
            "method",
            "outcome",
            "reason",
            "status",
            "target",
            "time_ms"
        ]
    );
    assert_eq!(o["event"], "connection");
    assert_eq!(o["time_ms"], 1_700_000_000_123u64);
    assert_eq!(o["client"], "192.0.2.7:51000");
    assert_eq!(o["outcome"], "refused");
    assert_eq!(o["method"], "CONNECT");
    assert_eq!(o["target"], "evil.example:443");
    assert_eq!(o["status"], 403);
    assert_eq!(o["reason"], "evil.example:443 is not on the allow-list");
    assert_eq!(o["duration_ms"], 42);
}

#[test]
fn a_tunnel_and_a_forward() {
    for (outcome, name, ended) in [
        (
            Outcome::Tunnelled(transfer(Ended::Closed)),
            "tunnelled",
            "closed",
        ),
        (
            Outcome::Forwarded(transfer(Ended::Idle)),
            "forwarded",
            "idle",
        ),
    ] {
        let line = connection_line(1, client(), &outcome, Duration::from_secs(2));
        let (o, keys) = object(&line);
        assert_eq!(
            keys,
            [
                "address",
                "client",
                "duration_ms",
                "ended",
                "event",
                "outcome",
                "target",
                "time_ms",
                "to_client",
                "to_upstream"
            ],
            "{name}"
        );
        assert_eq!(o["outcome"], name);
        assert_eq!(o["target"], "example.com:443");
        assert_eq!(o["address"], "93.184.216.34:443");
        assert_eq!(o["to_upstream"], 5);
        assert_eq!(o["to_client"], 7);
        assert_eq!(o["ended"], ended);
        assert_eq!(o["duration_ms"], 2000);
    }
}

#[test]
fn a_client_error() {
    let outcome = Outcome::ClientError {
        reason: "the client closed the connection before the request head was complete".into(),
    };
    let (o, keys) = object(&connection_line(
        1,
        client(),
        &outcome,
        Duration::from_millis(3),
    ));
    assert_eq!(
        keys,
        [
            "client",
            "duration_ms",
            "event",
            "outcome",
            "reason",
            "time_ms"
        ]
    );
    assert_eq!(o["outcome"], "client_error");
}

#[test]
fn quotes_and_newlines_in_a_reason_stay_on_one_line() {
    let reason = "said \"no\"\nand\r\nback\\slash \u{1}";
    let outcome = Outcome::ClientError {
        reason: reason.into(),
    };
    let line = connection_line(1, client(), &outcome, Duration::ZERO);
    let (o, _) = object(&line);
    assert_eq!(o["reason"], reason);
}

#[test]
fn start_reload_and_error_lines() {
    let (o, keys) = object(&start_line(5, "0.0.0.0:3128".parse().unwrap(), 3));
    assert_eq!(keys, ["event", "listen", "rules", "time_ms"]);
    assert_eq!(
        (o["event"].as_str(), o["listen"].as_str()),
        (Some("start"), Some("0.0.0.0:3128"))
    );
    assert_eq!(o["rules"], 3);

    let (o, keys) = object(&reload_line(6, 4));
    assert_eq!(keys, ["event", "rules", "time_ms"]);
    assert_eq!(o["event"], "reload");
    assert_eq!(o["rules"], 4);

    let (o, keys) = object(&reload_failed_line(7, "p.toml: allow[1]: \"bad\"\nline 2"));
    assert_eq!(keys, ["error", "event", "time_ms"]);
    assert_eq!(o["event"], "reload_failed");
    assert_eq!(o["error"], "p.toml: allow[1]: \"bad\"\nline 2");

    let (o, keys) = object(&accept_error_line(8, "too many open files"));
    assert_eq!(keys, ["error", "event", "time_ms"]);
    assert_eq!(o["event"], "accept_error");
}

#[test]
fn the_clock_is_unix_milliseconds() {
    // After 2023 and before 2100, in milliseconds.
    let now = now_ms();
    assert!(now > 1_700_000_000_000 && now < 4_102_444_800_000, "{now}");
}

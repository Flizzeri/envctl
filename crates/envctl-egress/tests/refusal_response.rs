#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Read;
use std::os::unix::net::UnixStream;

use envctl_egress::{Outcome, write_refusal};

#[test]
fn a_503_is_exactly_the_core_refusal_format() {
    let (mut ours, mut theirs) = UnixStream::pair().unwrap();
    let outcome = write_refusal(
        &mut ours,
        "-",
        "-",
        503,
        "the proxy is at its limit of 2 connections; try again shortly",
    );
    let mut got = Vec::new();
    theirs.read_to_end(&mut got).unwrap();
    let body = "envctl egress: refused - -: the proxy is at its limit of 2 connections; try again shortly\n";
    let expected = format!(
        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    assert_eq!(String::from_utf8(got).unwrap(), expected);
    assert_eq!(
        outcome,
        Outcome::Refused {
            method: "-".into(),
            target: "-".into(),
            status: 503,
            reason: "the proxy is at its limit of 2 connections; try again shortly".into(),
        }
    );
}

#[test]
fn newlines_in_the_target_or_reason_cannot_split_the_response() {
    let (mut ours, mut theirs) = UnixStream::pair().unwrap();
    let outcome = write_refusal(&mut ours, "GET", "/a\r\nX: y", 403, "no\nway");
    let mut got = Vec::new();
    theirs.read_to_end(&mut got).unwrap();
    let text = String::from_utf8(got).unwrap();
    let (_, body) = text.split_once("\r\n\r\n").unwrap();
    assert_eq!(body, "envctl egress: refused GET /a  X: y: no way\n");
    assert!(matches!(outcome, Outcome::Refused { status: 403, .. }));
}

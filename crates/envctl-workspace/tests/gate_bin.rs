//! The gate's binary: stdin in, exit status and one line on stderr out.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn run(input: &[u8]) -> (Option<i32>, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_envctl-mcp-gate"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let data = input.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn an_allowed_tool_exits_0_silently() {
    let (code, out, err) = run(br#"{"tool_name":"mcp__ccd_turn__wrap_up"}"#);
    assert_eq!((code, out.as_str(), err.as_str()), (Some(0), "", ""));
}

#[test]
fn a_tool_that_is_not_mcp_exits_0() {
    assert_eq!(run(br#"{"tool_name":"Bash"}"#).0, Some(0));
}

#[test]
fn a_tool_off_the_list_exits_2_with_one_line_on_stderr() {
    let (code, out, err) = run(br#"{"tool_name":"mcp__claude_in_chrome__navigate"}"#);
    assert_eq!(code, Some(2));
    assert_eq!(out, "");
    assert!(err.contains("mcp__claude_in_chrome__navigate"), "{err}");
    assert_eq!(err.matches('\n').count(), 1, "{err:?}");
}

#[test]
fn input_it_cannot_read_exits_2() {
    for input in [&b""[..], b"nope", b"[]", b"{}"] {
        assert_eq!(run(input).0, Some(2), "{input:?}");
    }
}

#[test]
fn input_over_one_mebibyte_exits_2() {
    let mut big = br#"{"tool_name":"Bash"}"#.to_vec();
    big.resize((1 << 20) + 1, b' ');
    assert_eq!(run(&big).0, Some(2));
}

#[test]
fn input_that_never_ends_is_blocked_after_about_five_seconds() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_envctl-mcp-gate"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _held_open = child.stdin.take().unwrap();
    let started = Instant::now();
    let out = child.wait_with_output().unwrap();
    let took = started.elapsed();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        took >= Duration::from_secs(4) && took < Duration::from_secs(15),
        "{took:?}"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("timed out"));
}

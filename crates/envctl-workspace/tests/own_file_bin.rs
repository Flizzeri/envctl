//! The own-file binary: whatever the input, exit 0 and nothing on stdout.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::process::{Command, Stdio};

fn run(input: &[u8]) -> (Option<i32>, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_envctl-own-file"))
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
fn it_always_exits_0_and_prints_nothing_to_stdout() {
    let big = vec![b'x'; 33 << 20];
    for input in [
        &b""[..],
        b"not json",
        b"{}",
        br#"{"tool_name":"Write","tool_input":{"file_path":"/work/a"}}"#,
        br#"{"tool_name":"Write","tool_input":{"file_path":"/etc/passwd"}}"#,
        &big,
    ] {
        let (code, out, _) = run(input);
        assert_eq!(code, Some(0));
        assert_eq!(out, "");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_refusal_is_one_line_on_stderr() {
    let (code, out, err) = run(b"not json");
    assert_eq!((code, out.as_str()), (Some(0), ""));
    assert!(err.starts_with("envctl-own-file: left alone: "), "{err}");
    assert_eq!(err.matches('\n').count(), 1, "{err:?}");
}

#[cfg(not(target_os = "linux"))]
#[test]
fn off_linux_it_does_nothing() {
    assert_eq!(run(b"not json"), (Some(0), String::new(), String::new()));
}

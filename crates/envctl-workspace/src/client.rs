//! The runner's client, `envctl-run`: it sends a request and its three
//! standard streams to the runner, passes INT, TERM and HUP on, and
//! returns the command's exit status. It never runs anything itself.

use std::io::{BufRead, BufReader, Read};
use std::os::unix::net::UnixStream;
#[cfg(target_os = "linux")]
use std::path::Path;

use crate::protocol::{FROM_CLIENT, Reply, Request, parse_reply};

/// The runner's socket.
pub const SOCKET: &str = crate::runner::SOCKET;

/// Why the client refuses: what was refused and why.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("refused: {what} ({why})")]
pub struct ClientError {
    pub what: String,
    pub why: String,
}

impl ClientError {
    pub fn new(what: impl Into<String>, why: impl Into<String>) -> ClientError {
        ClientError {
            what: what.into(),
            why: why.into(),
        }
    }
}

/// The line `envctl-run` prints before it exits 126.
pub fn refusal_line(error: &ClientError) -> String {
    let text = format!("envctl-run: refused: {} ({})", error.what, error.why);
    text.replace(['\n', '\r'], " ")
}

/// The request for these arguments (without the program's own name), this
/// working folder and this environment: only the allowed names are kept.
pub fn request_from(
    args: Vec<String>,
    cwd: String,
    env: impl IntoIterator<Item = (String, String)>,
) -> Request {
    Request {
        argv: args,
        cwd,
        env: env
            .into_iter()
            .filter(|(name, _)| FROM_CLIENT.contains(&name.as_str()))
            .collect(),
    }
}

/// Reads the runner's reply and returns the exit status. A refusal, a bad
/// reply and a closed connection are errors.
pub fn await_reply(stream: &UnixStream) -> Result<i32, ClientError> {
    // The reply is one short line; read no more than a sane amount.
    let mut reader = BufReader::new(stream.take(64 * 1024));
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Err(e) => return Err(ClientError::new("lost the runner", e.to_string())),
        Ok(0) => return Err(closed()),
        Ok(_) if !line.ends_with('\n') => return Err(closed()),
        Ok(_) => {}
    }
    match parse_reply(&line) {
        Ok(Reply::Exit(code)) => Ok(code),
        Ok(Reply::Refused(why)) => Err(ClientError::new("the runner said no", why)),
        Err(bad) => Err(ClientError::new("bad reply from the runner", bad.0)),
    }
}

fn closed() -> ClientError {
    ClientError::new(
        "the runner closed the connection without an exit status",
        "nothing is known to have run to completion",
    )
}

/// Connects to `socket` and sends the request with the three streams.
/// Returns the connection.
#[cfg(target_os = "linux")]
pub fn submit(
    socket: &Path,
    request: &Request,
    stdio: [std::os::fd::BorrowedFd<'_>; 3],
) -> Result<UnixStream, ClientError> {
    use std::io::{IoSlice, Write};
    use std::mem::MaybeUninit;

    use crate::protocol::encode_request;
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};

    let bytes =
        encode_request(request).map_err(|e| ClientError::new("cannot build the request", e.0))?;
    let stream = UnixStream::connect(socket).map_err(|e| {
        ClientError::new(
            "cannot reach the runner",
            format!("{}: {e}", socket.display()),
        )
    })?;
    let lost = |e: &dyn std::fmt::Display| {
        ClientError::new("cannot send the request to the runner", e.to_string())
    };
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(&stdio)) {
        return Err(lost(&"no room for the file descriptors"));
    }
    let sent = sendmsg(
        &stream,
        &[IoSlice::new(&bytes)],
        &mut control,
        SendFlags::empty(),
    )
    .map_err(|e| lost(&e))?;
    // The descriptors went with the first bytes; a signal can cut the rest.
    (&stream).write_all(&bytes[sent..]).map_err(|e| lost(&e))?;
    Ok(stream)
}

/// The whole client: sends the request with this process's own streams,
/// forwards INT, TERM and HUP while it waits, and returns the exit status.
#[cfg(target_os = "linux")]
pub fn run(socket: &Path, request: &Request) -> Result<i32, ClientError> {
    use std::io::Write;
    use std::os::fd::AsFd;

    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    use signal_hook::iterator::Signals;

    // Handlers first: a signal that arrives while connecting waits in the
    // iterator and is passed on once the connection exists.
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])
        .map_err(|e| ClientError::new("cannot watch for signals", e.to_string()))?;
    let stream = submit(
        socket,
        request,
        [
            std::io::stdin().as_fd(),
            std::io::stdout().as_fd(),
            std::io::stderr().as_fd(),
        ],
    )?;
    let writer = stream
        .try_clone()
        .map_err(|e| ClientError::new("cannot watch for signals", e.to_string()))?;
    std::thread::spawn(move || {
        for signal in signals.forever() {
            let _ = (&writer).write_all(format!("SIG {signal}\n").as_bytes());
        }
    });
    await_reply(&stream)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn the_request_has_the_arguments_the_folder_and_only_the_allowed_names() {
        let request = request_from(
            vec!["echo hi".to_string()],
            "/work".to_string(),
            env(&[
                ("TERM", "xterm"),
                ("GIT_EDITOR", "true"),
                ("CLAUDE_CODE_OAUTH_TOKEN", "sk-secret"),
                ("LD_PRELOAD", "/evil.so"),
                ("PATH", "/bin"),
                ("HTTPS_PROXY", "http://x"),
            ]),
        );
        assert_eq!(request.argv, vec!["echo hi".to_string()]);
        assert_eq!(request.cwd, "/work");
        assert_eq!(
            request.env.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["GIT_EDITOR", "TERM"]
        );
    }

    #[test]
    fn all_eight_names_pass() {
        let names = crate::protocol::FROM_CLIENT;
        let pairs: Vec<(String, String)> = names
            .iter()
            .map(|n| (n.to_string(), "v".to_string()))
            .collect();
        let request = request_from(vec![], "/".to_string(), pairs);
        assert_eq!(request.env.len(), 8);
    }

    #[test]
    fn the_refusal_line_has_the_documented_form() {
        let error = ClientError::new(
            "cannot reach the runner",
            "/run/envctl/runner.sock: No such file",
        );
        assert_eq!(
            refusal_line(&error),
            "envctl-run: refused: cannot reach the runner (/run/envctl/runner.sock: No such file)"
        );
    }

    fn reply_of(bytes: &[&[u8]]) -> Result<i32, ClientError> {
        let (mut server, client) = UnixStream::pair().unwrap();
        let chunks: Vec<Vec<u8>> = bytes.iter().map(|b| b.to_vec()).collect();
        let writer = std::thread::spawn(move || {
            for chunk in chunks {
                server.write_all(&chunk).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
        let result = await_reply(&client);
        writer.join().unwrap();
        result
    }

    #[test]
    fn an_exit_reply_gives_the_status() {
        assert_eq!(reply_of(&[b"EXIT 3\n"]), Ok(3));
        assert_eq!(reply_of(&[b"EXIT 143\n"]), Ok(143));
        assert_eq!(reply_of(&[b"EX", b"IT 7", b"\n"]), Ok(7));
    }

    #[test]
    fn a_refusal_is_an_error_with_the_runners_reason() {
        let error = reply_of(&[b"REFUSED cwd must be an absolute path\n"]).unwrap_err();
        assert_eq!(error.what, "the runner said no");
        assert_eq!(error.why, "cwd must be an absolute path");
    }

    #[test]
    fn a_bad_reply_is_an_error() {
        for bad in [&b"HELLO\n"[..], b"EXIT x\n", b"EXIT\n", b"\n"] {
            let error = reply_of(&[bad]).unwrap_err();
            assert!(error.what.contains("reply"), "{bad:?}: {error}");
        }
    }

    #[test]
    fn a_closed_connection_is_an_error() {
        for bytes in [&[][..], &[&b"EXI"[..]]] {
            let error = reply_of(bytes).unwrap_err();
            assert!(error.what.contains("closed the connection"), "{error}");
        }
    }
}

//! Reading and checking the request head.

use std::io::{self, Read};

pub(super) const MAX_HEAD: usize = 16 * 1024;
pub(super) const MAX_HEADERS: usize = 100;

pub(super) enum HeadError {
    /// The client closed or failed before the head was complete.
    Client(String),
    /// The head is not acceptable.
    Bad(String),
}

/// Why httparse refused a head, worded for the agent.
pub(super) fn parse_error(e: httparse::Error) -> String {
    match e {
        httparse::Error::TooManyHeaders => {
            format!("the request has more than {MAX_HEADERS} headers")
        }
        httparse::Error::Version => {
            "unsupported HTTP version; only HTTP/1.0 and HTTP/1.1 are accepted".to_string()
        }
        other => format!("malformed request head: {other}"),
    }
}

/// Read until the end of the head, never more than [`MAX_HEAD`] bytes in
/// total. Returns everything read and the length of the head within it; the
/// rest was read past the head.
pub(super) fn read_head(client: &mut impl Read) -> Result<(Vec<u8>, usize), HeadError> {
    let mut buf = vec![0u8; MAX_HEAD];
    let mut len = 0;
    loop {
        let n = match client.read(&mut buf[len..]) {
            Ok(0) => {
                return Err(HeadError::Client(
                    "the client closed the connection before the request head was complete"
                        .to_string(),
                ));
            }
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(HeadError::Client(format!(
                    "reading the request head failed: {e}"
                )));
            }
        };
        len += n;
        let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut request = httparse::Request::new(&mut headers);
        match request.parse(&buf[..len]) {
            Ok(httparse::Status::Complete(head_len)) => {
                buf.truncate(len);
                return Ok((buf, head_len));
            }
            Ok(httparse::Status::Partial) if len == MAX_HEAD => {
                return Err(HeadError::Bad(format!(
                    "the request head is longer than {MAX_HEAD} bytes"
                )));
            }
            Ok(httparse::Status::Partial) => {}
            Err(e) => return Err(HeadError::Bad(parse_error(e))),
        }
    }
}

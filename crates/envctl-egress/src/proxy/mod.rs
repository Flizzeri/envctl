//! The connection-handling core of the egress proxy: one client connection
//! in, one [`Outcome`] out. No listening, no threads per connection, no
//! timeouts: those belong to the binary. Name lookups and dialling are
//! behind traits so the logic runs without a network.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::os::unix::net::UnixStream;

use crate::address::choose_address;
use crate::host::Host;
use crate::policy::{Policy, Target};

mod forward;
mod head;
mod relay;

use head::{HeadError, MAX_HEADERS, read_head};

/// A connected byte stream the proxy can relay.
pub trait Stream: Read + Write + Send {
    /// A second handle to the same connection, for the other direction.
    fn try_clone(&self) -> io::Result<Box<dyn Stream>>;
    /// Close the write side only, so the peer sees end of file.
    fn shutdown_write(&self) -> io::Result<()>;
}

impl Stream for TcpStream {
    fn try_clone(&self) -> io::Result<Box<dyn Stream>> {
        Ok(Box::new(TcpStream::try_clone(self)?))
    }
    fn shutdown_write(&self) -> io::Result<()> {
        self.shutdown(Shutdown::Write)
    }
}

impl Stream for UnixStream {
    fn try_clone(&self) -> io::Result<Box<dyn Stream>> {
        Ok(Box::new(UnixStream::try_clone(self)?))
    }
    fn shutdown_write(&self) -> io::Result<()> {
        self.shutdown(Shutdown::Write)
    }
}

/// Looks a name up. The proxy never dials a name, only what this returns.
pub trait Resolver {
    fn resolve(&self, host: &Host, port: u16) -> io::Result<Vec<SocketAddr>>;
}

/// Opens a connection to exactly the address it is given.
pub trait Dialer {
    fn dial(&self, addr: SocketAddr) -> io::Result<Box<dyn Stream>>;
}

/// What happened to one client connection, for the binary to log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The proxy answered with an error status and closed.
    Refused {
        /// `-` when the head could not be read that far.
        method: String,
        /// `-` when the head could not be read that far.
        target: String,
        status: u16,
        reason: String,
    },
    /// A `CONNECT` tunnel that ran to the end.
    Tunnelled(Transfer),
    /// A plain-HTTP request that was forwarded and ran to the end.
    Forwarded(Transfer),
    /// The client went away or failed before sending a whole head.
    ClientError { reason: String },
}

/// An upstream connection that was opened and relayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    pub target: Target,
    /// The address that was dialled.
    pub address: SocketAddr,
    pub to_upstream: u64,
    pub to_client: u64,
}

/// A refusal in the making: the status to send and why.
struct Failure {
    status: u16,
    reason: String,
}

impl Failure {
    fn new(status: u16, reason: impl Into<String>) -> Self {
        Self {
            status,
            reason: reason.into(),
        }
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        403 => "Forbidden",
        502 => "Bad Gateway",
        504 => "Gateway Timeout",
        _ => "Error",
    }
}

/// Keep a client-supplied or error-supplied string on one line.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Answer with an error status, close, and say what happened.
fn refuse(client: &mut Box<dyn Stream>, method: &str, target: &str, failure: Failure) -> Outcome {
    let method = one_line(method);
    let target = one_line(target);
    let reason = one_line(&failure.reason);
    let body = format!("envctl egress: refused {method} {target}: {reason}\n");
    let response = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        failure.status,
        reason_phrase(failure.status),
        body.len()
    );
    // The client may already be gone; there is nobody left to tell.
    let _ = client.write_all(response.as_bytes());
    let _ = client.flush();
    let _ = client.shutdown_write();
    Outcome::Refused {
        method,
        target,
        status: failure.status,
        reason,
    }
}

/// Resolve, check and dial. The dialled address is the one that was checked.
fn open_upstream(
    target: &Target,
    resolver: &dyn Resolver,
    dialer: &dyn Dialer,
) -> Result<(Box<dyn Stream>, SocketAddr), Failure> {
    let addrs = resolver
        .resolve(&target.host, target.port)
        .map_err(|e| Failure::new(502, format!("the lookup of {} failed: {e}", target.host)))?;
    let address = choose_address(&addrs).map_err(|r| Failure::new(403, r.to_string()))?;
    match dialer.dial(address) {
        Ok(stream) => Ok((stream, address)),
        Err(e) if e.kind() == io::ErrorKind::TimedOut => Err(Failure::new(
            504,
            format!("connecting to {address} timed out"),
        )),
        Err(e) => Err(Failure::new(
            502,
            format!("connecting to {address} failed: {e}"),
        )),
    }
}

/// Serve one client connection.
pub fn handle<C: Stream + 'static>(
    client: C,
    policy: &Policy,
    resolver: &dyn Resolver,
    dialer: &dyn Dialer,
) -> Outcome {
    let mut client: Box<dyn Stream> = Box::new(client);
    let (buf, head_len) = match read_head(&mut client) {
        Ok(read) => read,
        Err(HeadError::Client(reason)) => return Outcome::ClientError { reason },
        Err(HeadError::Bad(reason)) => {
            return refuse(&mut client, "-", "-", Failure::new(400, reason));
        }
    };
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut request = httparse::Request::new(&mut headers);
    let parsed = request.parse(&buf[..head_len]);
    let (Ok(httparse::Status::Complete(_)), Some(method), Some(path), Some(minor)) =
        (parsed, request.method, request.path, request.version)
    else {
        let failure = Failure::new(400, "malformed request head");
        return refuse(&mut client, "-", "-", failure);
    };
    let mut refuse_with = |status: u16, reason: String| {
        refuse(&mut client, method, path, Failure::new(status, reason))
    };

    let mut hosts = request
        .headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("host"));
    let host_header = hosts.next();
    if hosts.next().is_some() {
        return refuse_with(400, "the request has more than one `Host` header".into());
    }
    let host_value = match host_header.map(|h| std::str::from_utf8(h.value)) {
        None => None,
        Some(Ok(v)) => Some(v),
        Some(Err(_)) => return refuse_with(400, "the `Host` header is not valid UTF-8".into()),
    };

    if method == "CONNECT" {
        let target = match policy.connect(path) {
            Ok(t) => t,
            Err(r) => return refuse_with(403, r.to_string()),
        };
        let (upstream, address) = match open_upstream(&target, resolver, dialer) {
            Ok(opened) => opened,
            Err(f) => return refuse_with(f.status, f.reason),
        };
        let leftover = &buf[head_len..];
        let greeting = b"HTTP/1.1 200 Connection established\r\n\r\n";
        return finish(
            client,
            upstream,
            greeting,
            leftover,
            base(target, address),
            Outcome::Tunnelled,
            (method, path),
        );
    }

    let mut connection_values = Vec::new();
    for h in request
        .headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("connection"))
    {
        match std::str::from_utf8(h.value) {
            Ok(v) => connection_values.push(v),
            Err(_) => return refuse_with(400, "the `Connection` header is not valid UTF-8".into()),
        }
    }
    let listed = forward::connection_tokens(connection_values.into_iter());
    if let Some(token) = forward::framing_token(&listed) {
        return refuse_with(
            400,
            format!("the `Connection` header names `{token}`, which the proxy cannot drop"),
        );
    }
    let target = match policy.http(path, host_value) {
        Ok(t) => t,
        Err(r) => return refuse_with(403, r.to_string()),
    };
    let (upstream, address) = match open_upstream(&target, resolver, dialer) {
        Ok(opened) => opened,
        Err(f) => return refuse_with(f.status, f.reason),
    };
    // The policy accepted `http://host[:80]/...`, so a `/` follows the host.
    let origin = path
        .split_once("://")
        .and_then(|(_, rest)| rest.find('/').and_then(|i| rest.get(i..)))
        .unwrap_or("/");
    // Header lines follow the request line, one per parsed header.
    let lines = buf[..head_len]
        .split(|b| *b == b'\n')
        .skip(1)
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l));
    let rewritten = forward::rewrite_head(
        method,
        origin,
        minor,
        request.headers.iter().map(|h| h.name).zip(lines),
        &listed,
    );
    let mut prefix = rewritten;
    prefix.extend_from_slice(&buf[head_len..]);
    finish(
        client,
        upstream,
        b"",
        &prefix,
        base(target, address),
        Outcome::Forwarded,
        (method, path),
    )
}

/// Relay, then say what was transferred.
fn finish(
    client: Box<dyn Stream>,
    upstream: Box<dyn Stream>,
    greeting: &[u8],
    prefix: &[u8],
    base: Transfer,
    outcome: fn(Transfer) -> Outcome,
    (method, path): (&str, &str),
) -> Outcome {
    match relay::relay(client, upstream, greeting, prefix) {
        Ok((to_upstream, to_client)) => outcome(Transfer {
            to_upstream,
            to_client,
            ..base
        }),
        Err((mut client, e)) => refuse(
            &mut client,
            method,
            path,
            Failure::new(502, format!("could not set up the relay: {e}")),
        ),
    }
}

/// A transfer record with no bytes counted yet.
fn base(target: Target, address: SocketAddr) -> Transfer {
    Transfer {
        target,
        address,
        to_upstream: 0,
        to_client: 0,
    }
}

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use envctl_egress::{
    Dialer, Ended, Host, Limits, Outcome, Policy, Resolver, Rule, Stream, Transfer, handle,
};

// ---- test doubles ----

enum Answer {
    Addrs(Vec<SocketAddr>),
    Err(io::ErrorKind),
}

struct FakeResolver {
    answer: Answer,
    calls: Mutex<Vec<(String, u16)>>,
}

impl FakeResolver {
    fn new(answer: Answer) -> Self {
        Self {
            answer,
            calls: Mutex::new(Vec::new()),
        }
    }
    fn addrs(addrs: &[&str]) -> Self {
        Self::new(Answer::Addrs(addrs.iter().map(|a| sock(a)).collect()))
    }
    fn calls(&self) -> Vec<(String, u16)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Resolver for FakeResolver {
    fn resolve(&self, host: &Host, port: u16) -> io::Result<Vec<SocketAddr>> {
        self.calls.lock().unwrap().push((host.to_string(), port));
        match &self.answer {
            Answer::Addrs(a) => Ok(a.clone()),
            Answer::Err(kind) => Err(io::Error::new(*kind, "simulated lookup failure")),
        }
    }
}

struct FakeDialer {
    result: Mutex<Option<io::Result<UnixStream>>>,
    calls: Mutex<Vec<SocketAddr>>,
}

impl FakeDialer {
    fn with(result: io::Result<UnixStream>) -> Self {
        Self {
            result: Mutex::new(Some(result)),
            calls: Mutex::new(Vec::new()),
        }
    }
    fn failing(kind: io::ErrorKind) -> Self {
        Self::with(Err(io::Error::new(kind, "simulated dial failure")))
    }
    /// A dialer that hands out one end of a pair; the other end is returned.
    fn upstream() -> (Self, UnixStream) {
        let (ours, theirs) = pair();
        (Self::with(Ok(ours)), theirs)
    }
    fn calls(&self) -> Vec<SocketAddr> {
        self.calls.lock().unwrap().clone()
    }
}

impl Dialer for FakeDialer {
    fn dial(&self, addr: SocketAddr) -> io::Result<Box<dyn Stream>> {
        self.calls.lock().unwrap().push(addr);
        match self.result.lock().unwrap().take() {
            Some(Ok(s)) => Ok(Box::new(s)),
            Some(Err(e)) => Err(e),
            None => Err(io::Error::other("dialled more than once")),
        }
    }
}

/// A client stream that counts the bytes the proxy reads from it, and how
/// many it had read when it first wrote (that is, before it refused).
struct Counting {
    inner: UnixStream,
    read: Arc<AtomicUsize>,
    read_at_first_write: Arc<AtomicUsize>,
}

impl Read for Counting {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read.fetch_add(n, Ordering::SeqCst);
        Ok(n)
    }
}
impl Write for Counting {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = self.read_at_first_write.compare_exchange(
            usize::MAX,
            self.read.load(Ordering::SeqCst),
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
        self.inner.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
impl Stream for Counting {
    fn try_clone(&self) -> io::Result<Box<dyn Stream>> {
        Ok(Box::new(Counting {
            inner: self.inner.try_clone()?,
            read: self.read.clone(),
            read_at_first_write: self.read_at_first_write.clone(),
        }))
    }
    fn shutdown_write(&self) -> io::Result<()> {
        self.inner.shutdown(std::net::Shutdown::Write)
    }
    fn shutdown_both(&self) -> io::Result<()> {
        self.inner.shutdown(std::net::Shutdown::Both)
    }
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(timeout)
    }
    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.inner.set_write_timeout(timeout)
    }
    fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.inner.set_nonblocking(nonblocking)
    }
}

// ---- helpers ----

/// Limits long enough that the tests that are not about time never meet them.
const LONG: Limits = Limits {
    head: Duration::from_secs(30),
    idle: Duration::from_secs(30),
};

/// A connected pair whose reads and writes give up after five seconds, so a
/// wrong `handle` fails a test instead of hanging it. The limits belong to
/// the socket, so clones made with `try_clone` share them.
fn pair() -> (UnixStream, UnixStream) {
    let (a, b) = UnixStream::pair().unwrap();
    for end in [&a, &b] {
        end.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        end.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    }
    (a, b)
}

fn sock(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

fn policy(rules: &[&str]) -> Policy {
    Policy::new(rules.iter().map(|r| Rule::parse(r).unwrap()))
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

fn parse_response(raw: &[u8]) -> Response {
    let text = String::from_utf8(raw.to_vec()).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").expect("a complete response");
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap();
    let status = status_line.split(' ').nth(1).unwrap().parse().unwrap();
    let headers = lines
        .map(|l| {
            let (k, v) = l.split_once(": ").unwrap();
            (k.to_string(), v.to_string())
        })
        .collect();
    Response {
        status,
        headers,
        body: body.to_string(),
    }
}

/// Send `request` from a client, run the proxy to the end, and return the
/// outcome and everything the proxy wrote back. For cases that never relay.
fn exchange(
    request: &[u8],
    policy: &Policy,
    resolver: &FakeResolver,
    dialer: &FakeDialer,
) -> (Outcome, Vec<u8>) {
    let (mut client, proxy_end) = pair();
    let request = request.to_vec();
    let mut reader = client.try_clone().unwrap();
    let writer = thread::spawn(move || {
        // The proxy may stop reading early; a failed write is expected then.
        let _ = client.write_all(&request);
        let _ = client.shutdown(std::net::Shutdown::Write);
    });
    let outcome = handle(proxy_end, policy, resolver, dialer, LONG);
    let mut response = Vec::new();
    reader.read_to_end(&mut response).unwrap();
    writer.join().unwrap();
    (outcome, response)
}

/// Assert a refusal: status, a body naming the reason, the fixed headers.
fn assert_refused(
    outcome: &Outcome,
    response: &[u8],
    status: u16,
    method: &str,
    target: &str,
    reason_contains: &str,
) {
    let r = parse_response(response);
    assert_eq!(r.status, status, "body: {}", r.body);
    assert!(
        r.body
            .starts_with(&format!("envctl egress: refused {method} {target}: ")),
        "body: {:?}",
        r.body
    );
    assert!(r.body.ends_with('\n'));
    assert_eq!(r.body.matches('\n').count(), 1, "one line: {:?}", r.body);
    assert!(
        r.body.contains(reason_contains),
        "body {:?} lacks {reason_contains:?}",
        r.body
    );
    let header = |name: &str| {
        r.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(header("Content-Type"), Some("text/plain; charset=utf-8"));
    assert_eq!(header("Connection"), Some("close"));
    assert_eq!(
        header("Content-Length").map(str::to_string),
        Some(r.body.len().to_string())
    );
    match outcome {
        Outcome::Refused {
            method: m,
            target: t,
            status: s,
            reason,
        } => {
            assert_eq!((m.as_str(), t.as_str(), *s), (method, target, status));
            assert!(reason.contains(reason_contains), "{reason}");
        }
        other => panic!("expected Refused, got {other:?}"),
    }
}

fn connect(target: &str) -> Vec<u8> {
    format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").into_bytes()
}

// ---- refusals: CONNECT ----

#[test]
fn connect_to_a_host_not_on_the_allow_list_is_403() {
    let resolver = FakeResolver::addrs(&["1.1.1.1:443"]);
    let (dialer, _up) = FakeDialer::upstream();
    let (outcome, response) = exchange(
        &connect("evil.example:443"),
        &policy(&["example.com"]),
        &resolver,
        &dialer,
    );
    assert_refused(
        &outcome,
        &response,
        403,
        "CONNECT",
        "evil.example:443",
        "not on the allow-list",
    );
    assert!(resolver.calls().is_empty());
    assert!(dialer.calls().is_empty());
}

#[test]
fn connect_to_an_ip_literal_is_403_and_nothing_is_resolved() {
    for target in ["10.0.0.1:443", "[::1]:443"] {
        let resolver = FakeResolver::addrs(&["1.1.1.1:443"]);
        let (dialer, _up) = FakeDialer::upstream();
        let (outcome, response) = exchange(
            &connect(target),
            &policy(&["example.com"]),
            &resolver,
            &dialer,
        );
        assert_refused(
            &outcome,
            &response,
            403,
            "CONNECT",
            target,
            "IP addresses are never allowed",
        );
        assert!(resolver.calls().is_empty(), "{target}");
        assert!(dialer.calls().is_empty(), "{target}");
    }
}

#[test]
fn an_allowed_host_resolving_to_a_private_address_is_403_naming_host_and_range() {
    let resolver = FakeResolver::addrs(&["10.0.0.1:443"]);
    let (dialer, _up) = FakeDialer::upstream();
    let (outcome, response) = exchange(
        &connect("api.example.com:443"),
        &policy(&["api.example.com"]),
        &resolver,
        &dialer,
    );
    assert_refused(
        &outcome,
        &response,
        403,
        "CONNECT",
        "api.example.com:443",
        "10.0.0.1 is in 10.0.0.0/8 (private network)",
    );
    assert_eq!(resolver.calls(), vec![("api.example.com".to_string(), 443)]);
    assert!(dialer.calls().is_empty());
}

#[test]
fn one_private_address_among_public_ones_refuses_the_whole_lookup() {
    let resolver = FakeResolver::addrs(&["1.1.1.1:443", "10.0.0.1:443"]);
    let (dialer, _up) = FakeDialer::upstream();
    let (outcome, response) = exchange(
        &connect("example.com:443"),
        &policy(&["example.com"]),
        &resolver,
        &dialer,
    );
    assert_refused(
        &outcome,
        &response,
        403,
        "CONNECT",
        "example.com:443",
        "10.0.0.1",
    );
    assert!(dialer.calls().is_empty());
}

#[test]
fn a_failed_lookup_is_502_and_an_empty_one_is_403() {
    let (dialer, _up) = FakeDialer::upstream();
    let resolver = FakeResolver::new(Answer::Err(io::ErrorKind::NotFound));
    let (outcome, response) = exchange(
        &connect("example.com:443"),
        &policy(&["example.com"]),
        &resolver,
        &dialer,
    );
    assert_refused(
        &outcome,
        &response,
        502,
        "CONNECT",
        "example.com:443",
        "simulated lookup failure",
    );
    assert!(dialer.calls().is_empty());

    let resolver = FakeResolver::addrs(&[]);
    let (outcome, response) = exchange(
        &connect("example.com:443"),
        &policy(&["example.com"]),
        &resolver,
        &dialer,
    );
    assert_refused(
        &outcome,
        &response,
        403,
        "CONNECT",
        "example.com:443",
        "resolved to no addresses",
    );
    assert!(dialer.calls().is_empty());
}

#[test]
fn a_dial_error_is_502_and_a_dial_timeout_is_504() {
    for (kind, status) in [
        (io::ErrorKind::ConnectionRefused, 502),
        (io::ErrorKind::TimedOut, 504),
    ] {
        let resolver = FakeResolver::addrs(&["1.1.1.1:443"]);
        let dialer = FakeDialer::failing(kind);
        let (outcome, response) = exchange(
            &connect("example.com:443"),
            &policy(&["example.com"]),
            &resolver,
            &dialer,
        );
        assert_refused(
            &outcome,
            &response,
            status,
            "CONNECT",
            "example.com:443",
            "1.1.1.1:443",
        );
        assert_eq!(dialer.calls(), vec![sock("1.1.1.1:443")]);
    }
}

// ---- refusals: the head ----

#[test]
fn a_garbage_head_is_400_and_nothing_is_resolved() {
    let resolver = FakeResolver::addrs(&["1.1.1.1:443"]);
    let (dialer, _up) = FakeDialer::upstream();
    let (outcome, response) = exchange(
        b"\x00\x01 not http at all\r\n\r\n",
        &policy(&["example.com"]),
        &resolver,
        &dialer,
    );
    assert_refused(&outcome, &response, 400, "-", "-", "malformed");
    assert!(resolver.calls().is_empty());
    assert!(dialer.calls().is_empty());
}

#[test]
fn a_head_over_the_cap_is_400_and_the_proxy_stops_reading_at_the_cap() {
    let mut request = b"GET http://example.com/ HTTP/1.1\r\nX-Big: ".to_vec();
    request.extend(std::iter::repeat_n(b'a', 40_000));
    let (mut client, proxy_end) = pair();
    let read = Arc::new(AtomicUsize::new(0));
    let read_at_refusal = Arc::new(AtomicUsize::new(usize::MAX));
    let counting = Counting {
        inner: proxy_end,
        read: read.clone(),
        read_at_first_write: read_at_refusal.clone(),
    };
    let mut reader = client.try_clone().unwrap();
    let writer = thread::spawn(move || {
        let _ = client.write_all(&request);
    });
    let resolver = FakeResolver::addrs(&["1.1.1.1:80"]);
    let (dialer, _up) = FakeDialer::upstream();
    let outcome = handle(
        counting,
        &policy(&["http://example.com"]),
        &resolver,
        &dialer,
        LONG,
    );
    let mut response = Vec::new();
    reader.read_to_end(&mut response).unwrap();
    writer.join().unwrap();
    assert_refused(&outcome, &response, 400, "-", "-", "16384");
    // The head was not buffered past the cap. Afterwards the proxy reads and
    // discards what the client still sends (bounded), so a total read count
    // would include that.
    assert_eq!(read_at_refusal.load(Ordering::SeqCst), 16 * 1024);
    assert!(resolver.calls().is_empty());
}

#[test]
fn more_than_100_headers_is_400() {
    let mut request = String::from("GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\n");
    for i in 0..100 {
        request.push_str(&format!("X-{i}: v\r\n"));
    }
    request.push_str("\r\n");
    let resolver = FakeResolver::addrs(&["1.1.1.1:80"]);
    let (dialer, _up) = FakeDialer::upstream();
    let (outcome, response) = exchange(
        request.as_bytes(),
        &policy(&["http://example.com"]),
        &resolver,
        &dialer,
    );
    assert_refused(&outcome, &response, 400, "-", "-", "100 headers");
    assert!(resolver.calls().is_empty());
}

#[test]
fn only_http_1_0_and_1_1_are_accepted() {
    let resolver = FakeResolver::addrs(&["1.1.1.1:443"]);
    let (dialer, _up) = FakeDialer::upstream();
    for version in ["HTTP/2.0", "HTTP/0.9", "HTTP/1.2"] {
        let request = format!("CONNECT example.com:443 {version}\r\n\r\n");
        let (outcome, response) = exchange(
            request.as_bytes(),
            &policy(&["example.com"]),
            &resolver,
            &dialer,
        );
        assert_refused(&outcome, &response, 400, "-", "-", "HTTP/1.0 and HTTP/1.1");
    }
    assert!(resolver.calls().is_empty());
}

#[test]
fn a_client_that_closes_before_the_head_ends_gets_no_response() {
    for partial in [
        &b""[..],
        b"CONNECT example.com:44",
        b"CONNECT example.com:443 HTTP/1.1\r\nHost: x\r\n",
    ] {
        let resolver = FakeResolver::addrs(&["1.1.1.1:443"]);
        let (dialer, _up) = FakeDialer::upstream();
        let (outcome, response) = exchange(partial, &policy(&["example.com"]), &resolver, &dialer);
        assert!(response.is_empty(), "{response:?}");
        assert!(
            matches!(outcome, Outcome::ClientError { .. }),
            "{outcome:?}"
        );
        assert!(resolver.calls().is_empty());
        assert!(dialer.calls().is_empty());
    }
}

// ---- refusals: plain HTTP ----

#[test]
fn plain_http_to_a_host_without_an_http_rule_is_403() {
    let resolver = FakeResolver::addrs(&["1.1.1.1:80"]);
    let (dialer, _up) = FakeDialer::upstream();
    let (outcome, response) = exchange(
        b"GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n",
        &policy(&["example.com", "example.com:22"]),
        &resolver,
        &dialer,
    );
    assert_refused(
        &outcome,
        &response,
        403,
        "GET",
        "http://example.com/",
        "http://example.com is not on the allow-list",
    );
    assert!(resolver.calls().is_empty());
    assert!(dialer.calls().is_empty());
}

#[test]
fn an_origin_form_request_is_403_with_the_absolute_form_message() {
    let resolver = FakeResolver::addrs(&["1.1.1.1:80"]);
    let (dialer, _up) = FakeDialer::upstream();
    let (outcome, response) = exchange(
        b"GET /x HTTP/1.1\r\nHost: example.com\r\n\r\n",
        &policy(&["http://example.com"]),
        &resolver,
        &dialer,
    );
    assert_refused(&outcome, &response, 403, "GET", "/x", "absolute-form");
    assert!(resolver.calls().is_empty());
}

#[test]
fn two_host_headers_are_400() {
    let resolver = FakeResolver::addrs(&["1.1.1.1:80"]);
    let (dialer, _up) = FakeDialer::upstream();
    let (outcome, response) = exchange(
        b"GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\nhost: example.com\r\n\r\n",
        &policy(&["http://example.com"]),
        &resolver,
        &dialer,
    );
    assert_refused(
        &outcome,
        &response,
        400,
        "GET",
        "http://example.com/",
        "more than one `Host`",
    );
    assert!(resolver.calls().is_empty());
}

#[test]
fn a_host_header_that_does_not_match_the_url_is_403() {
    let resolver = FakeResolver::addrs(&["1.1.1.1:80"]);
    let (dialer, _up) = FakeDialer::upstream();
    let (outcome, response) = exchange(
        b"GET http://example.com/ HTTP/1.1\r\nHost: other.org\r\n\r\n",
        &policy(&["http://example.com"]),
        &resolver,
        &dialer,
    );
    assert_refused(
        &outcome,
        &response,
        403,
        "GET",
        "http://example.com/",
        "does not match",
    );
    assert!(resolver.calls().is_empty());
}

#[test]
fn a_connection_header_may_not_name_headers_that_frame_the_request() {
    for named in ["Host", "Content-Length", "Transfer-Encoding"] {
        let request = format!(
            "POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nConnection: close, {named}\r\nContent-Length: 0\r\n\r\n"
        );
        let resolver = FakeResolver::addrs(&["1.1.1.1:80"]);
        let (dialer, _up) = FakeDialer::upstream();
        let (outcome, response) = exchange(
            request.as_bytes(),
            &policy(&["http://example.com"]),
            &resolver,
            &dialer,
        );
        assert_refused(
            &outcome,
            &response,
            400,
            "POST",
            "http://example.com/",
            named,
        );
        assert!(resolver.calls().is_empty(), "{named}");
    }
}

// ---- relaying ----

const REQUEST: &str = "POST http://example.com/p/q?x=1 HTTP/1.1\r\n\
Host: example.com\r\n\
Proxy-Authorization: Basic abc\r\n\
Proxy-Connection: keep-alive\r\n\
Keep-Alive: 5\r\n\
Connection: keep-alive, X-Secret\r\n\
X-Secret: s\r\n\
Accept:   */*\r\n\
X-Two: a\r\n\
Content-Length: 5\r\n\
\r\n\
hello";

const FORWARDED: &str = "POST /p/q?x=1 HTTP/1.1\r\n\
Host: example.com\r\n\
Accept:   */*\r\n\
X-Two: a\r\n\
Content-Length: 5\r\n\
Connection: close\r\n\
\r\n\
hello";

#[test]
fn plain_http_is_forwarded_in_origin_form_with_hop_by_hop_headers_removed() {
    let resolver = FakeResolver::addrs(&["93.184.216.34:80"]);
    let (dialer, mut upstream) = FakeDialer::upstream();
    let (mut client, proxy_end) = pair();
    let policy = policy(&["http://example.com"]);
    let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";

    let (outcome, seen_upstream, seen_client) = thread::scope(|s| {
        let proxy = s.spawn(|| handle(proxy_end, &policy, &resolver, &dialer, LONG));
        let up = s.spawn(move || {
            let mut got = Vec::new();
            upstream.read_to_end(&mut got).unwrap();
            upstream.write_all(reply).unwrap();
            got
        });
        client.write_all(REQUEST.as_bytes()).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let mut got = Vec::new();
        client.read_to_end(&mut got).unwrap();
        (proxy.join().unwrap(), up.join().unwrap(), got)
    });

    assert_eq!(String::from_utf8(seen_upstream).unwrap(), FORWARDED);
    assert_eq!(seen_client, reply);
    assert_eq!(resolver.calls(), vec![("example.com".to_string(), 80)]);
    assert_eq!(dialer.calls(), vec![sock("93.184.216.34:80")]);
    assert_eq!(
        outcome,
        Outcome::Forwarded(Transfer {
            target: envctl_egress::Target {
                host: Host::parse("example.com").unwrap(),
                port: 80
            },
            address: sock("93.184.216.34:80"),
            to_upstream: FORWARDED.len() as u64,
            to_client: reply.len() as u64,
            ended: Ended::Closed,
        })
    );
}

#[test]
fn connect_tunnels_both_ways_with_half_close_and_the_early_bytes() {
    let resolver = FakeResolver::addrs(&["8.8.8.8:443", "1.1.1.1:443"]);
    let (dialer, mut upstream) = FakeDialer::upstream();
    let (mut client, proxy_end) = pair();
    let policy = policy(&["example.com"]);

    let outcome = thread::scope(|s| {
        let proxy = s.spawn(|| handle(proxy_end, &policy, &resolver, &dialer, LONG));
        // The head and the first bytes of the tunnelled protocol in one write.
        client
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\nearly")
            .unwrap();
        let mut ok = [0u8; 39];
        client.read_exact(&mut ok).unwrap();
        assert_eq!(&ok, b"HTTP/1.1 200 Connection established\r\n\r\n");

        let mut early = [0u8; 5];
        upstream.read_exact(&mut early).unwrap();
        assert_eq!(&early, b"early");

        client.write_all(b"ping").unwrap();
        let mut ping = [0u8; 4];
        upstream.read_exact(&mut ping).unwrap();
        assert_eq!(&ping, b"ping");
        upstream.write_all(b"pong").unwrap();
        let mut pong = [0u8; 4];
        client.read_exact(&mut pong).unwrap();
        assert_eq!(&pong, b"pong");

        // The client half-closes: upstream sees EOF but can still answer.
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let mut rest = Vec::new();
        upstream.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty());
        upstream.write_all(b"bye").unwrap();
        upstream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut tail = Vec::new();
        client.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, b"bye");
        proxy.join().unwrap()
    });

    // Dialled exactly the first address chosen, resolved once, never again.
    assert_eq!(dialer.calls(), vec![sock("8.8.8.8:443")]);
    assert_eq!(resolver.calls(), vec![("example.com".to_string(), 443)]);
    assert_eq!(
        outcome,
        Outcome::Tunnelled(Transfer {
            target: envctl_egress::Target {
                host: Host::parse("example.com").unwrap(),
                port: 443
            },
            address: sock("8.8.8.8:443"),
            to_upstream: 9,
            to_client: 7,
            ended: Ended::Closed,
        })
    );
}

// ---- time limits ----

const HEAD: Duration = Duration::from_millis(500);
const IDLE: Duration = Duration::from_millis(200);
const SHORT: Limits = Limits {
    head: HEAD,
    idle: IDLE,
};
const MARGIN: Duration = Duration::from_secs(2);

fn assert_between(elapsed: Duration, low: Duration) {
    assert!(
        elapsed >= low && elapsed < low + MARGIN,
        "took {elapsed:?}, expected between {low:?} and {:?}",
        low + MARGIN
    );
}

fn assert_head_timeout(outcome: &Outcome, response: &[u8]) {
    assert_refused(
        outcome,
        response,
        408,
        "-",
        "-",
        "did not arrive within 0.5 seconds",
    );
}

/// Run `handle` on a client whose request is written by `send`. Returns the
/// outcome, the response, and the time from the start until the first byte of
/// the response reached the client (the proxy may keep the connection open a
/// while longer, to let the client finish sending).
fn timed_head(
    send: impl FnOnce(UnixStream) + Send,
) -> (Outcome, Vec<u8>, Duration, FakeResolver, FakeDialer) {
    let (client, proxy_end) = pair();
    let mut reader = client.try_clone().unwrap();
    let resolver = FakeResolver::addrs(&["1.1.1.1:443"]);
    let (dialer, _up) = FakeDialer::upstream();
    let policy = policy(&["example.com"]);
    thread::scope(|s| {
        let writer = s.spawn(move || send(client));
        let start = Instant::now();
        let response = s.spawn(move || {
            let mut response = Vec::new();
            let mut first = None;
            let mut chunk = [0u8; 4096];
            loop {
                let n = reader.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                first.get_or_insert_with(Instant::now);
                response.extend_from_slice(&chunk[..n]);
            }
            (response, first)
        });
        let outcome = handle(proxy_end, &policy, &resolver, &dialer, SHORT);
        let (response, first) = response.join().unwrap();
        let elapsed = first.map_or(Duration::ZERO, |f| f - start);
        writer.join().unwrap();
        (outcome, response, elapsed, resolver, dialer)
    })
}

#[test]
fn a_silent_client_gets_408_at_the_head_deadline() {
    let (outcome, response, elapsed, resolver, dialer) = timed_head(|client| {
        // Hold the connection open and say nothing until the proxy hangs up.
        thread::sleep(HEAD + Duration::from_millis(700));
        let _ = client.shutdown(std::net::Shutdown::Write);
    });
    assert_head_timeout(&outcome, &response);
    assert_between(elapsed, HEAD);
    assert!(resolver.calls().is_empty());
    assert!(dialer.calls().is_empty());
}

#[test]
fn a_trickling_client_is_cut_off_at_the_deadline_not_kept_alive_by_each_byte() {
    let request = connect("example.com:443");
    let (outcome, response, elapsed, resolver, _dialer) = timed_head(move |mut client| {
        for byte in request {
            // Each byte is well inside the deadline; all of them are not.
            if client.write_all(&[byte]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(60));
        }
    });
    assert_head_timeout(&outcome, &response);
    assert_between(elapsed, HEAD);
    assert!(resolver.calls().is_empty());
}

#[test]
fn a_head_that_completes_just_before_the_deadline_is_served() {
    let request = connect("evil.example:443");
    let (first, second) = request.split_at(10);
    let (first, second) = (first.to_vec(), second.to_vec());
    let (outcome, response, elapsed, _resolver, _dialer) = timed_head(move |mut client| {
        client.write_all(&first).unwrap();
        thread::sleep(HEAD - Duration::from_millis(150));
        client.write_all(&second).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
    });
    // Answered by the policy (403), not cut off by the deadline.
    assert_refused(
        &outcome,
        &response,
        403,
        "CONNECT",
        "evil.example:443",
        "not on the allow-list",
    );
    assert!(elapsed < HEAD, "{elapsed:?}");
}

#[test]
fn a_tunnel_is_not_idle_while_one_direction_still_moves() {
    let resolver = FakeResolver::addrs(&["8.8.8.8:443"]);
    let (dialer, mut upstream) = FakeDialer::upstream();
    let (mut client, proxy_end) = pair();
    let policy = policy(&["example.com"]);
    let chunks = 14; // one every IDLE/4: 700 ms, more than 3 x IDLE
    let outcome = thread::scope(|s| {
        let proxy = s.spawn(|| handle(proxy_end, &policy, &resolver, &dialer, SHORT));
        let up = s.spawn(move || {
            for _ in 0..chunks {
                thread::sleep(IDLE / 4);
                upstream.write_all(b"0123456789").unwrap();
            }
            upstream.shutdown(std::net::Shutdown::Write).unwrap();
            let mut rest = Vec::new();
            let _ = upstream.read_to_end(&mut rest);
        });
        client.write_all(&connect("example.com:443")).unwrap();
        let mut ok = [0u8; 39];
        client.read_exact(&mut ok).unwrap();
        let mut got = Vec::new();
        client.read_to_end(&mut got).unwrap();
        assert_eq!(got.len(), chunks * 10, "every byte arrived");
        // The client has nothing more to say.
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let outcome = proxy.join().unwrap();
        up.join().unwrap();
        outcome
    });
    match outcome {
        Outcome::Tunnelled(t) => {
            assert_eq!(t.ended, Ended::Closed);
            assert_eq!(t.to_client, (chunks * 10) as u64);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_silent_tunnel_ends_idle_and_both_sides_see_the_end() {
    let resolver = FakeResolver::addrs(&["8.8.8.8:443"]);
    let (dialer, mut upstream) = FakeDialer::upstream();
    let (mut client, proxy_end) = pair();
    let policy = policy(&["example.com"]);
    let start = Instant::now();
    let outcome = thread::scope(|s| {
        let proxy = s.spawn(|| handle(proxy_end, &policy, &resolver, &dialer, SHORT));
        client.write_all(&connect("example.com:443")).unwrap();
        let mut ok = [0u8; 39];
        client.read_exact(&mut ok).unwrap();
        let mut rest = Vec::new();
        client.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty());
        let mut rest = Vec::new();
        upstream.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty());
        proxy.join().unwrap()
    });
    assert_between(start.elapsed(), IDLE);
    match outcome {
        Outcome::Tunnelled(t) => {
            assert_eq!(t.ended, Ended::Idle);
            assert_eq!((t.to_upstream, t.to_client), (0, 0));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_silent_forwarded_request_ends_idle_too() {
    let resolver = FakeResolver::addrs(&["93.184.216.34:80"]);
    let (dialer, mut upstream) = FakeDialer::upstream();
    let (mut client, proxy_end) = pair();
    let policy = policy(&["http://example.com"]);
    let start = Instant::now();
    let outcome = thread::scope(|s| {
        let proxy = s.spawn(|| handle(proxy_end, &policy, &resolver, &dialer, SHORT));
        // Not shut down: the client keeps the connection open and says nothing.
        client
            .write_all(b"GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .unwrap();
        upstream.read_exact(&mut [0u8; 1]).unwrap();
        let mut rest = Vec::new();
        client.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty());
        let mut rest = Vec::new();
        upstream.read_to_end(&mut rest).unwrap();
        proxy.join().unwrap()
    });
    assert_between(start.elapsed(), IDLE);
    match outcome {
        Outcome::Forwarded(t) => assert_eq!(t.ended, Ended::Idle),
        other => panic!("{other:?}"),
    }
}

// ---- blocked writes ----

const BIG: usize = 4 * 1024 * 1024;

/// Open a tunnel through `handle` and run `scenario` with the client and
/// upstream test ends. Returns the outcome and the time from before the
/// request was sent.
fn tunnel_scenario(
    scenario: impl FnOnce(&mut UnixStream, UnixStream) + Send,
) -> (Outcome, Duration) {
    let resolver = FakeResolver::addrs(&["8.8.8.8:443"]);
    let (dialer, upstream) = FakeDialer::upstream();
    let (mut client, proxy_end) = pair();
    let policy = policy(&["example.com"]);
    let start = Instant::now();
    thread::scope(|s| {
        let proxy = s.spawn(|| handle(proxy_end, &policy, &resolver, &dialer, SHORT));
        client.write_all(&connect("example.com:443")).unwrap();
        let mut ok = [0u8; 39];
        client.read_exact(&mut ok).unwrap();
        scenario(&mut client, upstream);
        let outcome = proxy.join().unwrap();
        (outcome, start.elapsed())
    })
}

fn assert_idle(outcome: &Outcome, elapsed: Duration) {
    assert_between(elapsed, IDLE);
    match outcome {
        Outcome::Tunnelled(t) => assert_eq!(t.ended, Ended::Idle),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_client_that_never_reads_cannot_hold_the_relay_open() {
    let (outcome, elapsed) = tunnel_scenario(|client, mut upstream| {
        // The client is done sending and never reads: only a write is left.
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let writer = thread::spawn(move || upstream.write_all(&vec![7u8; BIG]));
        let result = writer.join().unwrap();
        assert!(result.is_err(), "upstream was never able to finish writing");
    });
    assert_idle(&outcome, elapsed);
}

#[test]
fn an_upstream_that_never_reads_cannot_hold_the_relay_open() {
    let (outcome, elapsed) = tunnel_scenario(|client, upstream| {
        // Upstream is done sending and never reads.
        upstream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut client = client.try_clone().unwrap();
        let writer = thread::spawn(move || client.write_all(&vec![7u8; BIG]));
        let result = writer.join().unwrap();
        assert!(
            result.is_err(),
            "the client was never able to finish writing"
        );
        drop(upstream);
    });
    assert_idle(&outcome, elapsed);
}

#[test]
fn a_slow_reader_that_keeps_taking_bytes_is_not_idle() {
    let size = 256 * 1024;
    let (outcome, elapsed) = tunnel_scenario(|client, mut upstream| {
        let writer = thread::spawn(move || {
            upstream.write_all(&vec![7u8; size]).unwrap();
            upstream.shutdown(std::net::Shutdown::Write).unwrap();
            let mut rest = Vec::new();
            let _ = upstream.read_to_end(&mut rest);
        });
        let mut total = 0;
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            thread::sleep(IDLE / 4);
            match client.read(&mut chunk).unwrap() {
                0 => break,
                n => total += n,
            }
        }
        assert_eq!(total, size, "every byte arrived");
        client.shutdown(std::net::Shutdown::Write).unwrap();
        writer.join().unwrap();
    });
    assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
    match outcome {
        Outcome::Tunnelled(t) => {
            assert_eq!(t.ended, Ended::Closed);
            assert_eq!(t.to_client, size as u64);
        }
        other => panic!("{other:?}"),
    }
}

// ---- lingering close ----

const LINGER: Duration = Duration::from_secs(2);

#[test]
fn a_client_still_sending_early_data_reads_the_whole_403() {
    // After a refused CONNECT a client may already be sending its TLS bytes.
    // Closing with those unread would reset the connection on Linux and the
    // client would lose the refusal.
    let (mut client, proxy_end) = pair();
    let mut reader = client.try_clone().unwrap();
    let resolver = FakeResolver::addrs(&["1.1.1.1:443"]);
    let (dialer, _up) = FakeDialer::upstream();
    let policy = policy(&["example.com"]);
    let outcome = thread::scope(|s| {
        let writer = s.spawn(move || {
            client.write_all(&connect("evil.example:443")).unwrap();
            client.write_all(&vec![0x16u8; 1024 * 1024]).unwrap();
            client.shutdown(std::net::Shutdown::Write).unwrap();
        });
        let outcome = handle(proxy_end, &policy, &resolver, &dialer, LONG);
        let mut response = Vec::new();
        reader.read_to_end(&mut response).unwrap();
        writer.join().unwrap();
        assert_refused(
            &outcome,
            &response,
            403,
            "CONNECT",
            "evil.example:443",
            "not on the allow-list",
        );
        outcome
    });
    assert!(matches!(outcome, Outcome::Refused { status: 403, .. }));
}

#[test]
fn a_refused_client_that_keeps_sending_forever_is_closed_at_the_deadline() {
    let (mut client, proxy_end) = pair();
    let mut reader = client.try_clone().unwrap();
    let resolver = FakeResolver::addrs(&["1.1.1.1:443"]);
    let (dialer, _up) = FakeDialer::upstream();
    let policy = policy(&["example.com"]);
    let (elapsed, response) = thread::scope(|s| {
        let writer = s.spawn(move || {
            client.write_all(&connect("evil.example:443")).unwrap();
            // Slow enough that 1 MiB takes far longer than the deadline, and
            // each read finds data: only a total deadline can end this.
            while client.write_all(&[0u8; 1024]).is_ok() {
                thread::sleep(Duration::from_millis(10));
            }
        });
        let start = Instant::now();
        handle(proxy_end, &policy, &resolver, &dialer, LONG);
        let elapsed = start.elapsed();
        let mut response = Vec::new();
        reader.read_to_end(&mut response).unwrap();
        writer.join().unwrap();
        (elapsed, response)
    });
    assert_between(elapsed, LINGER);
    assert_eq!(parse_response(&response).status, 403);
}

#[test]
fn a_refused_client_that_goes_quiet_without_closing_is_closed_at_the_deadline() {
    let (mut client, proxy_end) = pair();
    let resolver = FakeResolver::addrs(&["1.1.1.1:443"]);
    let (dialer, _up) = FakeDialer::upstream();
    let policy = policy(&["example.com"]);
    client.write_all(&connect("evil.example:443")).unwrap();
    let start = Instant::now();
    handle(proxy_end, &policy, &resolver, &dialer, LONG);
    assert_between(start.elapsed(), LINGER);
    let mut response = Vec::new();
    client.read_to_end(&mut response).unwrap();
    assert_eq!(parse_response(&response).status, 403);
}

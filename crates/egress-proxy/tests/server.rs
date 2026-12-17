#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egress_proxy::{ConnectionLimit, PolicyStore, Server, parse_policy};
use envctl_egress::{Dialer, Host, Limits, Resolver, Stream};
use serde_json::Value;

struct NoResolver;
impl Resolver for NoResolver {
    fn resolve(&self, _: &Host, _: u16) -> io::Result<Vec<SocketAddr>> {
        panic!("resolver failed");
    }
}

struct NoDialer;
impl Dialer for NoDialer {
    fn dial(&self, _: SocketAddr) -> io::Result<Box<dyn Stream>> {
        Err(io::Error::other("no network in tests"))
    }
}

fn pair() -> (UnixStream, UnixStream) {
    let (a, b) = UnixStream::pair().unwrap();
    for end in [&a, &b] {
        end.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        end.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    }
    (a, b)
}

fn server(allow: &str, max: usize) -> (Server, Arc<Mutex<Vec<String>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let server = Server {
        store: Arc::new(PolicyStore::new(
            parse_policy("test", &format!("allow = [{allow}]")).unwrap(),
        )),
        limit: ConnectionLimit::new(max),
        limits: Limits {
            head: Duration::from_secs(5),
            idle: Duration::from_secs(5),
        },
        resolver: Arc::new(NoResolver),
        dialer: Arc::new(NoDialer),
        log: Arc::new(move |line| sink.lock().unwrap().push(line)),
    };
    (server, lines)
}

fn peer() -> SocketAddr {
    "192.0.2.1:5000".parse().unwrap()
}

fn log_object(lines: &Mutex<Vec<String>>) -> serde_json::Map<String, Value> {
    let lines = lines.lock().unwrap();
    assert_eq!(lines.len(), 1, "{lines:?}");
    match serde_json::from_str(&lines[0]).unwrap() {
        Value::Object(o) => o,
        other => panic!("{other}"),
    }
}

#[test]
fn at_the_cap_a_connection_is_answered_503_without_a_thread_or_a_read() {
    let (server, lines) = server("", 1);
    let _held = server.limit.try_acquire().unwrap();
    let (mut client, proxy_end) = pair();
    // Nothing is sent: the proxy must not wait for a head.
    assert!(server.dispatch(proxy_end, peer()).is_none());
    let mut got = Vec::new();
    client.read_to_end(&mut got).unwrap();
    let body = "envctl egress: refused - -: the proxy is at its limit of 1 connections; try again shortly\n";
    assert_eq!(
        String::from_utf8(got).unwrap(),
        format!(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    );
    let o = log_object(&lines);
    assert_eq!(o["event"], "connection");
    assert_eq!(o["outcome"], "refused");
    assert_eq!(o["status"], 503);
    assert_eq!(o["client"], "192.0.2.1:5000");
}

#[test]
fn a_connection_under_the_cap_is_handled_logged_and_its_slot_released() {
    let (server, lines) = server("", 1);
    let (mut client, proxy_end) = pair();
    client
        .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
        .unwrap();
    let handle = server
        .dispatch(proxy_end, peer())
        .expect("a thread was started");
    let mut got = Vec::new();
    client.read_to_end(&mut got).unwrap();
    assert!(
        String::from_utf8(got)
            .unwrap()
            .starts_with("HTTP/1.1 403 Forbidden")
    );
    handle.join().unwrap();
    assert_eq!(server.limit.running(), 0);
    let o = log_object(&lines);
    assert_eq!(
        (o["outcome"].as_str(), o["status"].as_u64()),
        (Some("refused"), Some(403))
    );
    assert_eq!(o["method"], "CONNECT");
    assert_eq!(o["target"], "example.com:443");
}

#[test]
fn a_handler_that_panics_still_releases_its_slot() {
    let (server, _lines) = server(r#""example.com""#, 1);
    let (mut client, proxy_end) = pair();
    client
        .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
        .unwrap();
    let handle = server.dispatch(proxy_end, peer()).unwrap();
    assert!(handle.join().is_err(), "the resolver panicked");
    assert_eq!(server.limit.running(), 0);
    assert!(server.limit.try_acquire().is_some());
}

#[test]
fn at_the_cap_a_client_that_already_sent_its_head_still_reads_the_whole_503() {
    let (server, _lines) = server("", 1);
    let _held = server.limit.try_acquire().unwrap();
    let (mut client, proxy_end) = pair();
    // The head and some early bytes are already waiting when the proxy
    // answers; closing with them unread would reset the connection on Linux.
    client
        .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
        .unwrap();
    client.write_all(&[0x16u8; 2048]).unwrap();
    assert!(server.dispatch(proxy_end, peer()).is_none());
    let mut got = Vec::new();
    client.read_to_end(&mut got).unwrap();
    let text = String::from_utf8(got).unwrap();
    assert!(
        text.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
        "{text}"
    );
    assert!(text.ends_with("try again shortly\n"), "{text}");
}

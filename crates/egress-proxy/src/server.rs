//! Accepting connections and handing each to the core.

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use envctl_egress::{
    Dialer, Host, Limits, Resolver, Stream, discard_pending, handle, write_refusal,
};

use crate::cap::ConnectionLimit;
use crate::log::{accept_error_line, connection_line, now_ms};
use crate::store::PolicyStore;

/// Where log lines go; each call gets one complete JSON line, no newline.
pub type LogSink = Arc<dyn Fn(String) + Send + Sync>;

/// The real resolver: the system's, through `getaddrinfo`.
#[derive(Debug, Clone, Copy)]
pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve(&self, host: &Host, port: u16) -> io::Result<Vec<SocketAddr>> {
        Ok((host.as_str(), port).to_socket_addrs()?.collect())
    }
}

/// The real dialer: a TCP connection with a connect timeout.
#[derive(Debug, Clone, Copy)]
pub struct TcpDialer {
    pub timeout: Duration,
}

impl Dialer for TcpDialer {
    fn dial(&self, addr: SocketAddr) -> io::Result<Box<dyn Stream>> {
        Ok(Box::new(TcpStream::connect_timeout(&addr, self.timeout)?))
    }
}

/// Everything a connection handler needs.
pub struct Server {
    pub store: Arc<PolicyStore>,
    pub limit: Arc<ConnectionLimit>,
    pub limits: Limits,
    pub resolver: Arc<dyn Resolver + Send + Sync>,
    pub dialer: Arc<dyn Dialer + Send + Sync>,
    pub log: LogSink,
}

impl Server {
    /// Serve one accepted connection: on its own thread, or, when the cap is
    /// reached, answer 503 at once without reading or starting a thread.
    /// Returns the handler's thread, when there is one.
    pub fn dispatch<S: Stream + 'static>(
        &self,
        mut stream: S,
        peer: SocketAddr,
    ) -> Option<JoinHandle<()>> {
        let started = Instant::now();
        let Some(slot) = self.limit.try_acquire() else {
            // The response is small, but a client that never reads must not
            // hold up the accept loop.
            let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
            let reason = format!(
                "the proxy is at its limit of {} connections; try again shortly",
                self.limit.max()
            );
            // Read what is already waiting, so closing does not reset the
            // connection and cost the client its response. This thread must
            // not block, so no waiting for more: data that arrives after
            // this can still cause a reset on Linux.
            discard_pending(&mut stream);
            let outcome = write_refusal(&mut stream, "-", "-", 503, &reason);
            (self.log)(connection_line(now_ms(), peer, &outcome, started.elapsed()));
            return None;
        };
        let policy = self.store.current();
        let resolver = Arc::clone(&self.resolver);
        let dialer = Arc::clone(&self.dialer);
        let log = Arc::clone(&self.log);
        let limits = self.limits;
        let spawned = thread::Builder::new()
            .name("connection".into())
            .spawn(move || {
                // Held until the handler ends, however it ends.
                let _slot = slot;
                let outcome = handle(stream, &policy, &*resolver, &*dialer, limits);
                log(connection_line(now_ms(), peer, &outcome, started.elapsed()));
            });
        match spawned {
            Ok(handle) => Some(handle),
            Err(e) => {
                let message = format!("could not start a handler thread: {e}");
                (self.log)(accept_error_line(now_ms(), &message));
                None
            }
        }
    }

    /// Accept forever. An accept error is logged and the loop goes on after
    /// a short pause, so a persistent error does not spin.
    pub fn run(&self, listener: &TcpListener) -> ! {
        loop {
            match listener.accept() {
                Ok((stream, peer)) => {
                    self.dispatch(stream, peer);
                }
                Err(e) => {
                    (self.log)(accept_error_line(now_ms(), &e.to_string()));
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

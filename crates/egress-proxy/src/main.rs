//! The egress proxy binary: listen, serve, reload on SIGHUP, exit on
//! SIGTERM and SIGINT. Everything that can be tested lives in the library.

use std::io::{self, Write};
use std::net::TcpListener;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;

use clap::Parser;
use egress_proxy::{
    Args, ConnectionLimit, LogSink, PolicyStore, Server, SystemResolver, TcpDialer, load_policy,
    now_ms, reload_failed_line, reload_line, start_line,
};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

fn main() -> ExitCode {
    let args = Args::parse();

    let policy = match load_policy(&args.policy) {
        Ok(policy) => policy,
        Err(e) => {
            report(&format!("egress-proxy: {e}"));
            return ExitCode::from(2);
        }
    };
    let rules = policy.rules().len();
    let store = Arc::new(PolicyStore::new(policy));

    let log: LogSink = Arc::new(|line| report(&line));

    // PID 1 in a container ignores signals it has no handler for, so these
    // are handled explicitly, before anything is served.
    let mut signals = match Signals::new([SIGHUP, SIGTERM, SIGINT]) {
        Ok(signals) => signals,
        Err(e) => {
            report(&format!("egress-proxy: cannot handle signals: {e}"));
            return ExitCode::from(1);
        }
    };

    let listener = match TcpListener::bind(args.listen) {
        Ok(listener) => listener,
        Err(e) => {
            report(&format!(
                "egress-proxy: cannot listen on {}: {e}",
                args.listen
            ));
            return ExitCode::from(1);
        }
    };

    {
        let store = Arc::clone(&store);
        let log = Arc::clone(&log);
        let path = args.policy.clone();
        thread::spawn(move || {
            for signal in signals.forever() {
                match signal {
                    SIGHUP => match store.reload(&path) {
                        Ok(rules) => log(reload_line(now_ms(), rules)),
                        Err(e) => log(reload_failed_line(now_ms(), &e.to_string())),
                    },
                    // Open connections are dropped with the process.
                    _ => std::process::exit(0),
                }
            }
        });
    }

    let server = Server {
        store,
        limit: ConnectionLimit::new(usize::from(args.max_connections)),
        limits: args.limits(),
        resolver: Arc::new(SystemResolver),
        dialer: Arc::new(TcpDialer {
            timeout: args.dial_timeout(),
        }),
        log: Arc::clone(&log),
    };
    let listening = listener.local_addr().unwrap_or(args.listen);
    log(start_line(now_ms(), listening, rules));
    server.run(&listener)
}

/// One line on stderr. Nothing is ever written to stdout.
fn report(line: &str) {
    let _ = writeln!(io::stderr().lock(), "{line}");
}

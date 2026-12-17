//! Command line.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use envctl_egress::Limits;

/// The envctl egress proxy.
#[derive(Parser, Debug, Clone, PartialEq, Eq)]
#[command(name = "egress-proxy", version)]
pub struct Args {
    /// Address to listen on.
    #[arg(long, value_name = "ADDR:PORT")]
    pub listen: SocketAddr,
    /// The policy file: `allow = [...]`.
    #[arg(long, value_name = "FILE")]
    pub policy: PathBuf,
    /// Connections served at once; more are answered 503.
    #[arg(long, value_name = "N", default_value_t = 256, value_parser = clap::value_parser!(u16).range(1..))]
    pub max_connections: u16,
    /// Seconds a client has to send its request head.
    #[arg(long, value_name = "SECS", default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..))]
    pub head_timeout: u64,
    /// Seconds a relay may go without a byte moving.
    #[arg(long, value_name = "SECS", default_value_t = 300, value_parser = clap::value_parser!(u64).range(1..))]
    pub idle_timeout: u64,
    /// Seconds to wait when connecting upstream.
    #[arg(long, value_name = "SECS", default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..))]
    pub dial_timeout: u64,
}

impl Args {
    pub fn limits(&self) -> Limits {
        Limits {
            head: Duration::from_secs(self.head_timeout),
            idle: Duration::from_secs(self.idle_timeout),
        }
    }

    pub fn dial_timeout(&self) -> Duration {
        Duration::from_secs(self.dial_timeout)
    }
}

//! The pieces of the egress proxy binary that can be tested without a
//! network: flags, the policy file, log lines, the connection cap and the
//! policy reload.

mod cap;
mod cli;
mod log;
mod policy_file;
mod server;
mod store;

pub use cap::{ConnectionLimit, Slot};
pub use cli::Args;
pub use log::{
    accept_error_line, connection_line, now_ms, reload_failed_line, reload_line, start_line,
};
pub use policy_file::{MAX_ALLOW_ENTRIES, PolicyFileError, load_policy, parse_policy};
pub use server::{LogSink, Server, SystemResolver, TcpDialer};
pub use store::PolicyStore;

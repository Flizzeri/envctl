//! Egress allow-list rules and the checks the proxy applies to requests and
//! resolved addresses. See `docs/configuration.md` (Network) and
//! `docs/architecture.md` (Egress). No I/O: no network, no DNS, no files.

mod address;
mod host;
mod policy;
mod proxy;
mod refusal;
mod rule;

pub use address::{check_address, choose_address};
pub use host::{Host, HostError};
pub use policy::{Policy, Target};
pub use proxy::{
    Dialer, Ended, Limits, Outcome, Resolver, Stream, Transfer, discard_pending, handle,
    write_refusal,
};
pub use refusal::Refusal;
pub use rule::{PortError, Rule, RuleError};

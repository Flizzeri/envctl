//! Why the proxy refused a request or an address.

use std::net::{IpAddr, Ipv4Addr};

use crate::host::HostError;
use crate::rule::PortError;

/// A refusal, worded to be sent back to the agent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error(transparent)]
    Host(#[from] HostError),
    #[error(transparent)]
    Port(#[from] PortError),
    #[error("the CONNECT target has no port; write `host:port`")]
    MissingPort,
    #[error("{host}:{port} is not on the allow-list")]
    NotAllowed { host: String, port: u16 },
    #[error(
        "{host} has only an `http://` rule, which allows plain HTTP to port 80, not a CONNECT tunnel"
    )]
    HttpOnly { host: String },
    #[error("http://{host} is not on the allow-list")]
    HttpNotAllowed { host: String },
    #[error(
        "the request target must be absolute-form, `http://host/path`; plain HTTP through the proxy needs the full URL"
    )]
    NotAbsolute,
    #[error("the scheme `{0}` is not allowed; only `http` is forwarded (use CONNECT for HTTPS)")]
    Scheme(String),
    #[error("`@` is not allowed in the request URL; remove the user name")]
    UserInfo,
    #[error("`#` is not allowed in the request URL; remove the fragment")]
    Fragment,
    #[error("port `{0}` is not allowed; plain HTTP goes to port 80 only")]
    HttpPort(u16),
    #[error("the request URL has an empty path; write at least `/`")]
    EmptyPath,
    #[error("the request has no `Host` header; send one naming the same host as the URL")]
    MissingHostHeader,
    #[error(
        "the `Host` header `{header}` does not match the URL host `{url}`; they must name the same host"
    )]
    HostMismatch { url: String, header: String },
    #[error("the name resolved to no addresses; there is nothing to connect to")]
    EmptyLookup,
    #[error("{ip} is in {cidr} ({what}), which the proxy never reaches")]
    Address {
        ip: IpAddr,
        cidr: &'static str,
        what: &'static str,
    },
    #[error(
        "{ip} embeds the IPv4 address {embedded}, in {cidr} ({what}), which the proxy never reaches"
    )]
    EmbeddedAddress {
        ip: IpAddr,
        embedded: Ipv4Addr,
        cidr: &'static str,
        what: &'static str,
    },
}

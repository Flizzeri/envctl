//! Allow-list rules.

use std::fmt;

use crate::host::{Host, HostError, is_ip_literal};

/// One allow-list entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Rule {
    /// `example.com`: a CONNECT tunnel to port 443.
    Https { host: Host },
    /// `example.com:22`: a CONNECT tunnel to that port.
    Tunnel { host: Host, port: u16 },
    /// `http://example.com`: plain HTTP to port 80.
    Http { host: Host },
}

/// Why a port was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PortError {
    #[error("the port after `:` is empty; write the host alone or follow it with a port")]
    Empty,
    #[error(
        "port `{0}` is not valid; write plain decimal digits, with no sign, leading zeros or range"
    )]
    NotDecimal(String),
    #[error("port 0 is not valid; ports run from 1 to 65535")]
    Zero,
    #[error("port `{0}` is above 65535; ports run from 1 to 65535")]
    OutOfRange(String),
}

/// Why a rule was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuleError {
    #[error(transparent)]
    Host(#[from] HostError),
    #[error(transparent)]
    Port(#[from] PortError),
    #[error("write `{0}`, port 443 is the default")]
    Port443(String),
    #[error("write `{0}`, not `https://{0}`: HTTPS is the default")]
    HttpsScheme(String),
    #[error("the scheme `{0}://` is not supported; write `host`, `host:port` or `http://host`")]
    Scheme(String),
    #[error("`http://` rules allow port 80 only and take no port; remove the port")]
    HttpPort,
    #[error("`http://` rules take no path, not even `/`; write `http://example.com`")]
    HttpPath,
    #[error("`http://` rules take no query; write `http://example.com`")]
    HttpQuery,
    #[error("`http://` rules take no fragment; write `http://example.com`")]
    HttpFragment,
    #[error("`http://` rules take no user name; write `http://example.com`")]
    HttpUser,
}

/// Parse a port: plain decimal digits, 1 to 65535, no sign, no leading zero.
pub(crate) fn parse_port(s: &str) -> Result<u16, PortError> {
    if s.is_empty() {
        return Err(PortError::Empty);
    }
    if !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
        return Err(PortError::NotDecimal(s.to_string()));
    }
    match s.parse::<u16>() {
        Ok(0) => Err(PortError::Zero),
        Ok(port) => Ok(port),
        Err(_) => Err(PortError::OutOfRange(s.to_string())),
    }
}

/// A URL scheme: what precedes `://`.
fn split_scheme(input: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = input.split_once("://")?;
    let valid = !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid.then_some((scheme, rest))
}

fn parse_http(rest: &str) -> Result<Rule, RuleError> {
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if authority.contains('@') {
        return Err(RuleError::HttpUser);
    }
    if is_ip_literal(authority) {
        return Err(HostError::IpAddress.into());
    }
    if let Some((host, _port)) = authority.rsplit_once(':') {
        Host::parse(host)?;
        return Err(RuleError::HttpPort);
    }
    let host = Host::parse(authority)?;
    match tail.chars().next() {
        Some('/') => Err(RuleError::HttpPath),
        Some('?') => Err(RuleError::HttpQuery),
        Some('#') => Err(RuleError::HttpFragment),
        _ => Ok(Rule::Http { host }),
    }
}

impl Rule {
    /// Parse `example.com`, `example.com:22` or `http://example.com`.
    pub fn parse(input: &str) -> Result<Self, RuleError> {
        if let Some((scheme, rest)) = split_scheme(input) {
            return match scheme.to_ascii_lowercase().as_str() {
                "http" if scheme == "http" => parse_http(rest),
                "https" if scheme == "https" => Err(RuleError::HttpsScheme(rest.to_string())),
                "http" | "https" => Err(HostError::Uppercase.into()),
                _ => Err(RuleError::Scheme(scheme.to_string())),
            };
        }
        if is_ip_literal(input) {
            return Err(HostError::IpAddress.into());
        }
        match input.rsplit_once(':') {
            None => Ok(Rule::Https {
                host: Host::parse(input)?,
            }),
            Some((host, port)) => {
                let host = Host::parse(host)?;
                match parse_port(port)? {
                    443 => Err(RuleError::Port443(host.to_string())),
                    port => Ok(Rule::Tunnel { host, port }),
                }
            }
        }
    }
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Rule::Https { host } => write!(f, "{host}"),
            Rule::Tunnel { host, port } => write!(f, "{host}:{port}"),
            Rule::Http { host } => write!(f, "http://{host}"),
        }
    }
}

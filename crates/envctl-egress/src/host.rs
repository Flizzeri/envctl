//! A validated DNS name.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

const MAX_LABEL: usize = 63;
const MAX_HOST: usize = 253;

/// A DNS name in the form the allow-list accepts: lowercase ASCII, at least
/// two labels, never an IP address.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Host(String);

/// Why a host was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    #[error("the host is empty; name the host, such as `example.com`")]
    Empty,
    #[error("wildcards are not supported; name each host")]
    Wildcard,
    #[error("IP addresses are never allowed; name the host")]
    IpAddress,
    #[error("the host contains non-ASCII characters; write the name in its `xn--` form")]
    NonAscii,
    #[error("the host contains uppercase letters; write the name in lowercase")]
    Uppercase,
    #[error("the host ends with `.`; remove the trailing dot")]
    TrailingDot,
    #[error("the host has an empty label; separate labels with single dots")]
    EmptyLabel,
    #[error(
        "the host contains `{0}`, which is not allowed; use only lowercase letters, digits, `-` and `.`"
    )]
    InvalidChar(char),
    #[error("the label `{0}` starts or ends with `-`; labels must not")]
    HyphenAtEdge(String),
    #[error("a label is {0} characters long; labels are at most 63")]
    LabelTooLong(usize),
    #[error("the host is {0} characters long; at most 253 are allowed")]
    TooLong(usize),
    #[error(
        "the last label `{0}` starts with a digit; a host name ends in a top-level domain, which starts with a letter. Resolvers read names like this as IP addresses"
    )]
    LastLabelDigit(String),
    #[error(
        "the host has a single label; write a name with at least two labels, such as `example.com`"
    )]
    SingleLabel,
    #[error(
        "names under `{0}` refer to this machine or the local network, which the proxy never reaches"
    )]
    Local(&'static str),
}

impl Host {
    /// Validate `input` as a host. Case is not folded: uppercase is refused.
    pub fn parse(input: &str) -> Result<Self, HostError> {
        if input.is_empty() {
            return Err(HostError::Empty);
        }
        if input.contains('*') {
            return Err(HostError::Wildcard);
        }
        if is_ip_literal(input) || input.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return Err(HostError::IpAddress);
        }
        if !input.is_ascii() {
            return Err(HostError::NonAscii);
        }
        if input.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err(HostError::Uppercase);
        }
        if input.ends_with('.') {
            return Err(HostError::TrailingDot);
        }
        let labels: Vec<&str> = input.split('.').collect();
        if labels.iter().any(|l| l.is_empty()) {
            return Err(HostError::EmptyLabel);
        }
        // `split` yields at least one label, and none is empty here.
        let last = labels.last().copied().unwrap_or_default();
        if last.starts_with(|c: char| c.is_ascii_digit()) {
            return Err(HostError::LastLabelDigit(last.to_string()));
        }
        for label in &labels {
            if let Some(c) = label
                .chars()
                .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-'))
            {
                return Err(HostError::InvalidChar(c));
            }
            if label.starts_with('-') || label.ends_with('-') {
                return Err(HostError::HyphenAtEdge((*label).to_string()));
            }
            if label.len() > MAX_LABEL {
                return Err(HostError::LabelTooLong(label.len()));
            }
        }
        if input.len() > MAX_HOST {
            return Err(HostError::TooLong(input.len()));
        }
        if labels.len() < 2 {
            return Err(HostError::SingleLabel);
        }
        match last {
            "localhost" => Err(HostError::Local("localhost")),
            "local" => Err(HostError::Local("local")),
            _ => Ok(Self(input.to_string())),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether `s` is an IP address written as a literal: a bracketed address,
/// or a bare IPv6 or dotted IPv4 address.
pub(crate) fn is_ip_literal(s: &str) -> bool {
    s.starts_with('[') || s.parse::<Ipv6Addr>().is_ok() || s.parse::<Ipv4Addr>().is_ok()
}

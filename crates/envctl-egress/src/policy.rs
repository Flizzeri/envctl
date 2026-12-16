//! Deciding requests against the allow-list.

use crate::host::{Host, HostError, is_ip_literal};
use crate::refusal::Refusal;
use crate::rule::{Rule, parse_port};

const HTTP_PORT: u16 = 80;
const HTTPS_PORT: u16 = 443;

/// The allow-list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    rules: Vec<Rule>,
}

/// An allowed destination: the host to resolve and the port to dial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: Host,
    pub port: u16,
}

impl Policy {
    pub fn new(rules: impl IntoIterator<Item = Rule>) -> Self {
        Self {
            rules: rules.into_iter().collect(),
        }
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// Decide a `CONNECT host:port` request. The host is compared
    /// case-insensitively.
    pub fn connect(&self, authority: &str) -> Result<Target, Refusal> {
        if is_ip_literal(authority) {
            return Err(HostError::IpAddress.into());
        }
        let (host, port) = authority.rsplit_once(':').ok_or(Refusal::MissingPort)?;
        let host = Host::parse(&host.to_ascii_lowercase())?;
        let port = parse_port(port)?;
        let allowed = self.rules.iter().any(|rule| match rule {
            Rule::Https { host: h } => *h == host && port == HTTPS_PORT,
            Rule::Tunnel { host: h, port: p } => *h == host && *p == port,
            Rule::Http { .. } => false,
        });
        if allowed {
            Ok(Target { host, port })
        } else if self.has_only_http_rule(&host) {
            Err(Refusal::HttpOnly {
                host: host.to_string(),
            })
        } else {
            Err(Refusal::NotAllowed {
                host: host.to_string(),
                port,
            })
        }
    }

    /// Whether `host` has an `http://` rule and no other rule.
    fn has_only_http_rule(&self, host: &Host) -> bool {
        let mut http = false;
        for rule in &self.rules {
            match rule {
                Rule::Http { host: h } if h == host => http = true,
                Rule::Https { host: h } | Rule::Tunnel { host: h, .. } if h == host => {
                    return false;
                }
                _ => {}
            }
        }
        http
    }

    /// Decide a plain-HTTP forward-proxy request: an absolute-form target
    /// `http://host[:80]/path` whose host matches the `Host` header.
    pub fn http(&self, request_target: &str, host_header: Option<&str>) -> Result<Target, Refusal> {
        let (scheme, rest) = request_target
            .split_once("://")
            .ok_or(Refusal::NotAbsolute)?;
        if !scheme.eq_ignore_ascii_case("http") {
            return Err(Refusal::Scheme(scheme.to_ascii_lowercase()));
        }
        if request_target.contains('@') {
            return Err(Refusal::UserInfo);
        }
        if request_target.contains('#') {
            return Err(Refusal::Fragment);
        }
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(end);
        let authority = authority.to_ascii_lowercase();
        if is_ip_literal(&authority) {
            return Err(HostError::IpAddress.into());
        }
        let host = match authority.rsplit_once(':') {
            None => Host::parse(&authority)?,
            Some((host, port)) => {
                let host = Host::parse(host)?;
                match parse_port(port)? {
                    HTTP_PORT => host,
                    other => return Err(Refusal::HttpPort(other)),
                }
            }
        };
        if !path.starts_with('/') {
            return Err(Refusal::EmptyPath);
        }
        let header = host_header.ok_or(Refusal::MissingHostHeader)?;
        let lowered = header.to_ascii_lowercase();
        let header_host = lowered.strip_suffix(":80").unwrap_or(&lowered);
        if header_host != host.as_str() {
            return Err(Refusal::HostMismatch {
                url: host.to_string(),
                header: header.to_string(),
            });
        }
        if self
            .rules
            .iter()
            .any(|rule| matches!(rule, Rule::Http { host: h } if *h == host))
        {
            Ok(Target {
                host,
                port: HTTP_PORT,
            })
        } else {
            Err(Refusal::HttpNotAllowed {
                host: host.to_string(),
            })
        }
    }
}

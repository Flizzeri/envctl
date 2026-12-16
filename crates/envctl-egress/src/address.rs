//! Which addresses the proxy may dial.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::refusal::Refusal;

/// A refused IPv4 range: base address, prefix length, CIDR text, what it is.
type V4Range = (Ipv4Addr, u32, &'static str, &'static str);
/// A refused IPv6 range, the same way.
type V6Range = (Ipv6Addr, u32, &'static str, &'static str);

const V4_REFUSED: &[V4Range] = &[
    (Ipv4Addr::new(0, 0, 0, 0), 8, "0.0.0.0/8", "this network"),
    (
        Ipv4Addr::new(10, 0, 0, 0),
        8,
        "10.0.0.0/8",
        "private network",
    ),
    (
        Ipv4Addr::new(100, 64, 0, 0),
        10,
        "100.64.0.0/10",
        "shared address space",
    ),
    (Ipv4Addr::new(127, 0, 0, 0), 8, "127.0.0.0/8", "loopback"),
    (
        Ipv4Addr::new(169, 254, 0, 0),
        16,
        "169.254.0.0/16",
        "link-local",
    ),
    (
        Ipv4Addr::new(172, 16, 0, 0),
        12,
        "172.16.0.0/12",
        "private network",
    ),
    (
        Ipv4Addr::new(192, 0, 0, 0),
        24,
        "192.0.0.0/24",
        "IETF protocol assignments",
    ),
    (
        Ipv4Addr::new(192, 0, 2, 0),
        24,
        "192.0.2.0/24",
        "documentation",
    ),
    (
        Ipv4Addr::new(192, 88, 99, 0),
        24,
        "192.88.99.0/24",
        "6to4 relay anycast",
    ),
    (
        Ipv4Addr::new(192, 168, 0, 0),
        16,
        "192.168.0.0/16",
        "private network",
    ),
    (
        Ipv4Addr::new(198, 18, 0, 0),
        15,
        "198.18.0.0/15",
        "benchmarking",
    ),
    (
        Ipv4Addr::new(198, 51, 100, 0),
        24,
        "198.51.100.0/24",
        "documentation",
    ),
    (
        Ipv4Addr::new(203, 0, 113, 0),
        24,
        "203.0.113.0/24",
        "documentation",
    ),
    (Ipv4Addr::new(224, 0, 0, 0), 4, "224.0.0.0/4", "multicast"),
    (Ipv4Addr::new(240, 0, 0, 0), 4, "240.0.0.0/4", "reserved"),
];

/// Ordered: the narrow `::/128` and `::1/128` come before `::/96`, so the
/// message names the most specific range.
const V6_REFUSED: &[V6Range] = &[
    (Ipv6Addr::UNSPECIFIED, 128, "::/128", "unspecified address"),
    (Ipv6Addr::LOCALHOST, 128, "::1/128", "loopback"),
    (Ipv6Addr::UNSPECIFIED, 96, "::/96", "IPv4-compatible"),
    (
        Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 0),
        64,
        "100::/64",
        "discard-only",
    ),
    (
        Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0),
        23,
        "2001::/23",
        "IETF protocol assignments",
    ),
    (
        Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0),
        32,
        "2001:db8::/32",
        "documentation",
    ),
    (
        Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0),
        16,
        "2002::/16",
        "6to4",
    ),
    (
        Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0),
        20,
        "3fff::/20",
        "documentation",
    ),
    (
        Ipv6Addr::new(0x64, 0xff9b, 1, 0, 0, 0, 0, 0),
        48,
        "64:ff9b:1::/48",
        "local-use NAT64",
    ),
    (
        Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0),
        7,
        "fc00::/7",
        "unique local",
    ),
    (
        Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0),
        10,
        "fe80::/10",
        "link-local",
    ),
    (
        Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 0),
        10,
        "fec0::/10",
        "site-local",
    ),
    (
        Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0),
        8,
        "ff00::/8",
        "multicast",
    ),
];

/// `::ffff:0:0/96`, IPv4-mapped.
const MAPPED_PREFIX: u128 = 0xffff_0000_0000;
/// `64:ff9b::/96`, NAT64.
const NAT64_PREFIX: u128 = 0x0064_ff9b_0000_0000_0000_0000_0000_0000;

fn in_range(addr: u128, base: u128, prefix: u32, bits: u32) -> bool {
    let host_bits = bits - prefix;
    // Shifting by the full width is not defined; a /0 is never in the lists.
    addr >> host_bits == base >> host_bits
}

fn refused_v4(ip: Ipv4Addr) -> Option<(&'static str, &'static str)> {
    let n = u128::from(u32::from(ip));
    V4_REFUSED
        .iter()
        .find(|(base, prefix, _, _)| in_range(n, u128::from(u32::from(*base)), *prefix, 32))
        .map(|(_, _, cidr, what)| (*cidr, *what))
}

fn refused_v6(ip: Ipv6Addr) -> Option<(&'static str, &'static str)> {
    let n = u128::from(ip);
    V6_REFUSED
        .iter()
        .find(|(base, prefix, _, _)| in_range(n, u128::from(*base), *prefix, 128))
        .map(|(_, _, cidr, what)| (*cidr, *what))
}

/// The IPv4 address embedded in an IPv4-mapped or NAT64 address.
fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let n = u128::from(ip);
    let low = || Ipv4Addr::from((n & 0xffff_ffff) as u32);
    if in_range(n, MAPPED_PREFIX, 96, 128) || in_range(n, NAT64_PREFIX, 96, 128) {
        Some(low())
    } else {
        None
    }
}

/// Refuse every address that is not public, naming the range.
pub fn check_address(ip: IpAddr) -> Result<(), Refusal> {
    match ip {
        IpAddr::V4(v4) => match refused_v4(v4) {
            Some((cidr, what)) => Err(Refusal::Address { ip, cidr, what }),
            None => Ok(()),
        },
        IpAddr::V6(v6) => {
            if let Some(embedded) = embedded_v4(v6) {
                return match refused_v4(embedded) {
                    Some((cidr, what)) => Err(Refusal::EmbeddedAddress {
                        ip,
                        embedded,
                        cidr,
                        what,
                    }),
                    None => Ok(()),
                };
            }
            match refused_v6(v6) {
                Some((cidr, what)) => Err(Refusal::Address { ip, cidr, what }),
                None => Ok(()),
            }
        }
    }
}

/// Pick the address to dial from a lookup: refuse if it is empty or if any
/// address is refused, otherwise return the first.
pub fn choose_address(addrs: &[SocketAddr]) -> Result<SocketAddr, Refusal> {
    let first = addrs.first().ok_or(Refusal::EmptyLookup)?;
    for addr in addrs {
        check_address(addr.ip())?;
    }
    Ok(*first)
}

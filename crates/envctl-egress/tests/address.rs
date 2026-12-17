#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use envctl_egress::{Refusal, check_address, choose_address};

/// A CIDR range, parsed here independently of the implementation.
struct Cidr {
    text: &'static str,
    base: u128,
    bits: u32,
    prefix: u32,
}

impl Cidr {
    fn new(text: &'static str) -> Self {
        let (addr, prefix) = text.split_once('/').unwrap();
        let prefix: u32 = prefix.parse().unwrap();
        let ip: IpAddr = addr.parse().unwrap();
        let (base, bits) = match ip {
            IpAddr::V4(v4) => (u128::from(u32::from(v4)), 32),
            IpAddr::V6(v6) => (u128::from(v6), 128),
        };
        Self {
            text,
            base,
            bits,
            prefix,
        }
    }

    fn size_mask(&self) -> u128 {
        let host_bits = self.bits - self.prefix;
        if host_bits == 128 {
            u128::MAX
        } else {
            (1u128 << host_bits) - 1
        }
    }

    fn first(&self) -> u128 {
        self.base
    }

    fn last(&self) -> u128 {
        self.base | self.size_mask()
    }

    fn make(&self, n: u128) -> IpAddr {
        if self.bits == 32 {
            IpAddr::V4(Ipv4Addr::from(n as u32))
        } else {
            IpAddr::V6(Ipv6Addr::from(n))
        }
    }

    fn contains(&self, ip: IpAddr) -> bool {
        let n = match (ip, self.bits) {
            (IpAddr::V4(v4), 32) => u128::from(u32::from(v4)),
            (IpAddr::V6(v6), 128) => u128::from(v6),
            _ => return false,
        };
        n >= self.first() && n <= self.last()
    }
}

const V4: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.88.99.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    "224.0.0.0/4",
    "240.0.0.0/4",
];

const V6: &[&str] = &[
    "::/128",
    "::1/128",
    "::/96",
    "100::/64",
    "2001::/23",
    "2001:db8::/32",
    "2002::/16",
    "3fff::/20",
    "64:ff9b:1::/48",
    "fc00::/7",
    "fe80::/10",
    "fec0::/10",
    "ff00::/8",
];

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

fn refusal(addr: IpAddr) -> String {
    match check_address(addr) {
        Ok(()) => panic!("{addr} should be refused"),
        Err(e) => e.to_string(),
    }
}

fn check_ranges(ranges: &[&'static str]) {
    let all: Vec<Cidr> = ranges.iter().map(|r| Cidr::new(r)).collect();
    for range in &all {
        for edge in [range.first(), range.last()] {
            let addr = range.make(edge);
            let message = refusal(addr);
            // Where ranges nest (::/128 and ::1/128 inside ::/96), the message
            // names the most specific one.
            let named = all
                .iter()
                .filter(|r| r.contains(addr))
                .max_by_key(|r| r.prefix)
                .unwrap();
            assert!(
                message.contains(named.text),
                "{addr} in {}: message {message:?} does not name {}",
                range.text,
                named.text
            );
            assert!(message.contains(&addr.to_string()), "{message:?}");
        }
        // One address just outside, each side, when it exists and no other
        // listed range covers it: it is public.
        let max = if range.bits == 32 {
            u128::from(u32::MAX)
        } else {
            u128::MAX
        };
        let mut outside = Vec::new();
        if range.first() > 0 {
            outside.push(range.first() - 1);
        }
        if range.last() < max {
            outside.push(range.last() + 1);
        }
        for n in outside {
            let addr = range.make(n);
            if all.iter().any(|r| r.contains(addr)) {
                continue;
            }
            assert_eq!(
                check_address(addr),
                Ok(()),
                "{addr} is next to {} but public",
                range.text
            );
        }
    }
}

#[test]
fn every_ipv4_range_is_refused_at_both_edges() {
    check_ranges(V4);
}

#[test]
fn every_ipv6_range_is_refused_at_both_edges() {
    check_ranges(V6);
}

#[test]
fn messages_name_the_address_and_the_range() {
    assert_eq!(
        refusal(ip("10.0.0.5")),
        "10.0.0.5 is in 10.0.0.0/8 (private network), which the proxy never reaches"
    );
    assert_eq!(
        refusal(ip("127.0.0.1")),
        "127.0.0.1 is in 127.0.0.0/8 (loopback), which the proxy never reaches"
    );
    assert_eq!(
        refusal(ip("169.254.169.254")),
        "169.254.169.254 is in 169.254.0.0/16 (link-local), which the proxy never reaches"
    );
    assert_eq!(
        refusal(ip("::1")),
        "::1 is in ::1/128 (loopback), which the proxy never reaches"
    );
    assert_eq!(
        refusal(ip("fe80::1")),
        "fe80::1 is in fe80::/10 (link-local), which the proxy never reaches"
    );
}

#[test]
fn public_addresses_are_allowed() {
    for text in [
        "1.1.1.1",
        "8.8.8.8",
        "93.184.216.34",
        "172.15.255.255",
        "172.32.0.0",
        "100.63.255.255",
        "100.128.0.0",
        "223.255.255.255",
        "2606:4700:4700::1111",
        "2001:4860:4860::8888",
        "2a00:1450:4001::200e",
        "2000::1",
        "::1:0:0",
        "3ffe::1",
        "64:ff9b:0:1::1",
    ] {
        assert_eq!(check_address(ip(text)), Ok(()), "{text}");
    }
}

#[test]
fn embedded_ipv4_is_judged_by_the_ipv4_rules() {
    let v4: Vec<Cidr> = V4.iter().map(|r| Cidr::new(r)).collect();
    let mut probes: Vec<Ipv4Addr> = Vec::new();
    for r in &v4 {
        probes.push(Ipv4Addr::from(r.first() as u32));
        probes.push(Ipv4Addr::from(r.last() as u32));
    }
    for public in ["1.1.1.1", "8.8.8.8", "93.184.216.34"] {
        probes.push(public.parse().unwrap());
    }
    for v in probes {
        let refused_v4 = check_address(IpAddr::V4(v)).is_err();
        let o = v.octets();
        let mapped = IpAddr::V6(Ipv6Addr::from(
            0xffff_0000_0000u128 | u128::from(u32::from(v)),
        ));
        let nat64 = IpAddr::V6(Ipv6Addr::from(
            0x0064_ff9b_0000_0000_0000_0000_0000_0000u128 | u128::from(u32::from(v)),
        ));
        for wrapped in [mapped, nat64] {
            let result = check_address(wrapped);
            assert_eq!(result.is_err(), refused_v4, "{wrapped} (embeds {v})");
            if let Err(e) = result {
                let message = e.to_string();
                assert!(
                    message.contains(&format!("embeds the IPv4 address {v}")),
                    "{message}"
                );
                let range = v4.iter().find(|r| r.contains(IpAddr::V4(v))).unwrap();
                assert!(message.contains(range.text), "{message} / {o:?}");
            }
        }
    }
    assert_eq!(
        refusal(ip("::ffff:10.0.0.5")),
        "::ffff:10.0.0.5 embeds the IPv4 address 10.0.0.5, in 10.0.0.0/8 (private network), which the proxy never reaches"
    );
    assert_eq!(check_address(ip("::ffff:1.1.1.1")), Ok(()));
    assert_eq!(check_address(ip("64:ff9b::1.1.1.1")), Ok(()));
}

#[test]
fn the_embedding_ranges_have_exact_edges() {
    // ::ffff:0:0/96 and 64:ff9b::/96 are judged by the embedded address only;
    // addresses just outside the /96 are ordinary IPv6 and public here.
    assert_eq!(check_address(ip("::fffe:ffff:ffff")), Ok(()));
    assert_eq!(check_address(ip("0:0:0:1:0:ffff:1.1.1.1")), Ok(()));
    assert_eq!(check_address(ip("64:ff9b::1:1.1.1.1")), Ok((),));
    assert_eq!(check_address(ip("64:ff9a::1.1.1.1")), Ok(()));
    assert!(check_address(ip("::ffff:127.0.0.1")).is_err());
    assert!(check_address(ip("64:ff9b::127.0.0.1")).is_err());
}

fn sock(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

#[test]
fn choose_address_returns_the_first_when_all_are_public() {
    let addrs = [sock("1.1.1.1:443"), sock("[2606:4700:4700::1111]:443")];
    assert_eq!(choose_address(&addrs), Ok(addrs[0]));
    let addrs = [sock("[2606:4700:4700::1111]:22"), sock("1.1.1.1:22")];
    assert_eq!(choose_address(&addrs), Ok(addrs[0]));
}

#[test]
fn choose_address_refuses_an_empty_lookup() {
    assert_eq!(choose_address(&[]), Err(Refusal::EmptyLookup));
    assert_eq!(
        Refusal::EmptyLookup.to_string(),
        "the name resolved to no addresses; there is nothing to connect to"
    );
}

#[test]
fn choose_address_refuses_the_whole_lookup_if_any_address_is_refused() {
    for addrs in [
        vec![sock("10.0.0.5:443")],
        vec![sock("1.1.1.1:443"), sock("10.0.0.5:443")],
        vec![sock("10.0.0.5:443"), sock("1.1.1.1:443")],
        vec![sock("1.1.1.1:443"), sock("[::1]:443")],
    ] {
        let err = choose_address(&addrs).unwrap_err();
        let culprit = addrs
            .iter()
            .find(|a| check_address(a.ip()).is_err())
            .unwrap();
        assert_eq!(err, check_address(culprit.ip()).unwrap_err());
        assert!(err.to_string().contains(&culprit.ip().to_string()));
    }
    assert_eq!(
        choose_address(&[sock("1.1.1.1:443"), sock("10.0.0.5:443")])
            .unwrap_err()
            .to_string(),
        "10.0.0.5 is in 10.0.0.0/8 (private network), which the proxy never reaches"
    );
}

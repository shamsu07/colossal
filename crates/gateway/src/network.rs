//! Which IP addresses a gateway connects to.
//!
//! Whoever owns a name decides what it resolves to, so what a name looks like says nothing.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

/// Where a tool may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Network {
    Public,
    /// Also in private networks and on the machine itself, as its owner wants it.
    Private,
}

/// What an address belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Public,
    Private,
    /// No tool is there: what clouds tell their machines, such as keys, is at such addresses, or
    /// they stand for many machines or none.
    Never,
}

type Range4 = (Ipv4Addr, u32, Kind);
type Range6 = (Ipv6Addr, u32, Kind);

const fn v4(start: [u8; 4], bits: u32, kind: Kind) -> Range4 {
    let [a, b, c, d] = start;
    (Ipv4Addr::new(a, b, c, d), bits, kind)
}

const fn v6(a: u16, b: u16, last: u16, bits: u32, kind: Kind) -> Range6 {
    (Ipv6Addr::new(a, b, 0, 0, 0, 0, 0, last), bits, kind)
}

/// By IANA's registries of special addresses, and what clouds use. The first that fits counts, and
/// the rest is public.
const V4: [Range4; 17] = [
    // Alibaba's and Azure's, amid others that are private and public.
    v4([100, 100, 100, 200], 32, Kind::Never),
    v4([168, 63, 129, 16], 32, Kind::Never),
    v4([10, 0, 0, 0], 8, Kind::Private),
    v4([100, 64, 0, 0], 10, Kind::Private),
    v4([127, 0, 0, 0], 8, Kind::Private),
    v4([172, 16, 0, 0], 12, Kind::Private),
    v4([192, 168, 0, 0], 16, Kind::Private),
    v4([0, 0, 0, 0], 8, Kind::Never),
    // Link-local, where most clouds have it.
    v4([169, 254, 0, 0], 16, Kind::Never),
    v4([192, 0, 0, 0], 24, Kind::Never),
    v4([192, 0, 2, 0], 24, Kind::Never),
    v4([192, 88, 99, 0], 24, Kind::Never),
    v4([198, 18, 0, 0], 15, Kind::Never),
    v4([198, 51, 100, 0], 24, Kind::Never),
    v4([203, 0, 113, 0], 24, Kind::Never),
    v4([224, 0, 0, 0], 4, Kind::Never),
    v4([240, 0, 0, 0], 4, Kind::Never),
];

/// As above, but the rest isn't given out, and never.
const V6: [Range6; 9] = [
    // Amazon's and Google's, amid private ones.
    v6(0xfd00, 0x0ec2, 0, 32, Kind::Never),
    v6(0xfd20, 0x00ce, 0, 32, Kind::Never),
    v6(0xfc00, 0, 0, 7, Kind::Private),
    v6(0, 0, 1, 128, Kind::Private),
    // Tunnels, whose addresses hold others, and examples.
    v6(0x2001, 0, 0, 23, Kind::Never),
    v6(0x2001, 0x0db8, 0, 32, Kind::Never),
    v6(0x2002, 0, 0, 16, Kind::Never),
    v6(0x3fff, 0, 0, 20, Kind::Never),
    v6(0x2000, 0, 0, 3, Kind::Public),
];

impl Network {
    pub(crate) fn has(self, address: IpAddr) -> bool {
        match (kind(address), self) {
            (Kind::Public, _) | (Kind::Private, Self::Private) => true,
            (Kind::Private, Self::Public) | (Kind::Never, _) => false,
        }
    }
}

fn kind(address: IpAddr) -> Kind {
    match address {
        IpAddr::V4(address) => {
            let bits = address.to_bits();
            let mut ranges = V4.iter();
            let range = ranges.find(|(start, len, _)| (bits ^ start.to_bits()) >> (32 - len) == 0);
            range.map_or(Kind::Public, |(_, _, kind)| *kind)
        }
        IpAddr::V6(address) => {
            if let Some(inner) = inner(address) {
                return kind(IpAddr::V4(inner));
            }
            let bits = address.to_bits();
            let mut ranges = V6.iter();
            let range = ranges.find(|(start, len, _)| (bits ^ start.to_bits()) >> (128 - len) == 0);
            range.map_or(Kind::Never, |(_, _, kind)| *kind)
        }
    }
}

/// The IPv4 address that a connection to this one reaches: the system itself takes it out of
/// `::ffff:0:0/96`, and a NAT64 on the way out of `64:ff9b::/96`.
fn inner(address: Ipv6Addr) -> Option<Ipv4Addr> {
    let [.., a, b, c, d] = address.octets();
    match address.segments() {
        [0, 0, 0, 0, 0, 0xffff, ..] | [0x64, 0xff9b, 0, 0, 0, 0, ..] => {
            Some(Ipv4Addr::new(a, b, c, d))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_are_public() {
        let public = "1.1.1.1 9.255.255.255 11.0.0.0 100.63.255.255 100.128.0.0 126.255.255.255
            128.0.0.0 169.253.255.255 169.255.0.0 172.15.255.255 172.32.0.0 192.0.1.0 192.167.255.255
            192.169.0.0 198.17.255.255 198.20.0.0 223.255.255.255 2606:4700::1111 2001:200::1
            2003::1 3ffe::1 ::ffff:1.1.1.1 64:ff9b::1.1.1.1";
        let private = "10.0.0.0 10.255.255.255 100.64.0.0 100.127.255.255 127.0.0.1 127.255.255.255
            172.16.0.0 172.31.255.255 192.168.0.0 192.168.255.255 ::1 fc00::1 fdff::1
            ::ffff:127.0.0.1 ::ffff:a00:1 64:ff9b::10.0.0.1";
        let never = "0.0.0.0 0.255.255.255 169.254.0.0 169.254.169.254 169.254.255.255 192.0.0.192
            192.0.2.1 192.88.99.1 198.18.0.0 198.19.255.255 198.51.100.1 203.0.113.1 224.0.0.1
            239.255.255.255 240.0.0.1 255.255.255.255 100.100.100.200 168.63.129.16
            :: ::2 ::127.0.0.1 ::ffff:169.254.169.254 64:ff9b::169.254.169.254 64:ff9b:1::1 100::1
            2001::1 2001:db8::1 2002:7f00:1::1 3fff::1 4000::1 5f00::1 fe80::1 fec0::1 ff02::1
            fd00:ec2::254 fd20:ce::254";
        for (addresses, expected) in [
            (public, Kind::Public),
            (private, Kind::Private),
            (never, Kind::Never),
        ] {
            for address in addresses.split_whitespace() {
                assert_eq!(kind(address.parse().unwrap()), expected, "{address}");
            }
        }
        let has = |network: Network, address: &str| network.has(address.parse().unwrap());
        for network in [Network::Public, Network::Private] {
            assert!(has(network, "1.1.1.1"));
            assert!(!has(network, "169.254.169.254"));
        }
        assert!(has(Network::Private, "10.0.0.1"));
        assert!(!has(Network::Public, "10.0.0.1"));
    }
}

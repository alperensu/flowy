//! The private IPv4 addresses of this computer, for the "which network do I share on" picker.

use std::net::Ipv4Addr;

use crate::wire::is_private_lan_ipv4;

/// One private IPv4 address and the adapter it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanInterface {
    /// Adapter name as the OS reports it (for display only).
    pub name: String,
    pub address: Ipv4Addr,
    /// Subnet mask of the address (`255.255.255.0` when the OS does not say).
    pub netmask: Ipv4Addr,
    /// Directed broadcast address of the subnet, used by the UDP announcement. Derived from
    /// address and mask when the OS does not give one.
    pub broadcast: Ipv4Addr,
}

impl LanInterface {
    /// Both addresses are in the same subnet of this interface.
    pub fn same_subnet(&self, other: Ipv4Addr) -> bool {
        let m = u32::from(self.netmask);
        u32::from(self.address) & m == u32::from(other) & m
    }
}

/// The directed broadcast address of `addr/mask`.
pub fn broadcast_of(addr: Ipv4Addr, mask: Ipv4Addr) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(addr) | !u32::from(mask))
}

/// Private IPv4 addresses of the up adapters (10/8, 172.16/12, 192.168/16, 169.254/16), most
/// useful first: ordinary home/office ranges before link-local. Loopback and public addresses
/// are never listed.
pub fn private_interfaces() -> Vec<LanInterface> {
    let all = if_addrs::get_if_addrs().unwrap_or_default();
    filter_private(
        all.into_iter()
            .filter(|i| !i.is_loopback())
            .filter_map(|i| match &i.addr {
                if_addrs::IfAddr::V4(v4) => Some((i.name.clone(), v4.ip, v4.netmask, v4.broadcast)),
                if_addrs::IfAddr::V6(_) => None,
            }),
    )
}

type RawInterface = (String, Ipv4Addr, Ipv4Addr, Option<Ipv4Addr>);

fn filter_private(items: impl IntoIterator<Item = RawInterface>) -> Vec<LanInterface> {
    let mut out: Vec<LanInterface> = items
        .into_iter()
        .filter(|(_, a, _, _)| is_private_lan_ipv4(*a))
        .map(|(name, address, mask, broadcast)| {
            let netmask = if mask.is_unspecified() {
                Ipv4Addr::new(255, 255, 255, 0)
            } else {
                mask
            };
            LanInterface {
                name,
                address,
                netmask,
                broadcast: broadcast.unwrap_or_else(|| broadcast_of(address, netmask)),
            }
        })
        .collect();
    out.sort_by_key(|i| (i.address.is_link_local(), i.address));
    out.dedup_by_key(|i| i.address);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_ranges_are_listed_and_link_local_comes_last() {
        let m = Ipv4Addr::new(255, 255, 255, 0);
        let list = filter_private([
            ("lo".to_string(), Ipv4Addr::new(127, 0, 0, 1), m, None),
            ("wan".to_string(), Ipv4Addr::new(8, 8, 8, 8), m, None),
            ("apipa".to_string(), Ipv4Addr::new(169, 254, 3, 4), m, None),
            ("wifi".to_string(), Ipv4Addr::new(192, 168, 1, 20), m, None),
            ("vpn".to_string(), Ipv4Addr::new(10, 0, 0, 5), m, None),
            ("cgnat".to_string(), Ipv4Addr::new(100, 64, 0, 1), m, None),
        ]);
        let ips: Vec<_> = list.iter().map(|i| i.address.to_string()).collect();
        assert_eq!(ips, ["10.0.0.5", "192.168.1.20", "169.254.3.4"]);
    }

    #[test]
    fn broadcast_and_subnet_follow_the_mask() {
        let m = Ipv4Addr::new(255, 255, 255, 0);
        let list = filter_private([("wifi".to_string(), Ipv4Addr::new(192, 168, 1, 20), m, None)]);
        assert_eq!(list[0].broadcast, Ipv4Addr::new(192, 168, 1, 255));
        assert!(list[0].same_subnet(Ipv4Addr::new(192, 168, 1, 77)));
        assert!(!list[0].same_subnet(Ipv4Addr::new(192, 168, 2, 20)));
        assert_eq!(
            broadcast_of(Ipv4Addr::new(10, 1, 2, 3), Ipv4Addr::new(255, 0, 0, 0)),
            Ipv4Addr::new(10, 255, 255, 255)
        );
    }

    #[test]
    fn the_real_machine_never_returns_a_public_address() {
        for i in private_interfaces() {
            assert!(is_private_lan_ipv4(i.address));
        }
    }
}

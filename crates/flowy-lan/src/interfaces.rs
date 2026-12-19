//! The private IPv4 addresses of this computer, for the "which network do I share on" picker.

use std::net::Ipv4Addr;

use crate::wire::is_private_lan_ipv4;

/// One private IPv4 address and the adapter it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanInterface {
    /// Adapter name as the OS reports it (for display only).
    pub name: String,
    pub address: Ipv4Addr,
}

/// Private IPv4 addresses of the up adapters (10/8, 172.16/12, 192.168/16, 169.254/16), most
/// useful first: ordinary home/office ranges before link-local. Loopback and public addresses
/// are never listed.
pub fn private_interfaces() -> Vec<LanInterface> {
    let all = if_addrs::get_if_addrs().unwrap_or_default();
    filter_private(
        all.into_iter()
            .filter(|i| !i.is_loopback())
            .filter_map(|i| match i.ip() {
                std::net::IpAddr::V4(v4) => Some((i.name, v4)),
                std::net::IpAddr::V6(_) => None,
            }),
    )
}

fn filter_private(items: impl IntoIterator<Item = (String, Ipv4Addr)>) -> Vec<LanInterface> {
    let mut out: Vec<LanInterface> = items
        .into_iter()
        .filter(|(_, a)| is_private_lan_ipv4(*a))
        .map(|(name, address)| LanInterface { name, address })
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
        let list = filter_private([
            ("lo".to_string(), Ipv4Addr::new(127, 0, 0, 1)),
            ("wan".to_string(), Ipv4Addr::new(8, 8, 8, 8)),
            ("apipa".to_string(), Ipv4Addr::new(169, 254, 3, 4)),
            ("wifi".to_string(), Ipv4Addr::new(192, 168, 1, 20)),
            ("vpn".to_string(), Ipv4Addr::new(10, 0, 0, 5)),
            ("cgnat".to_string(), Ipv4Addr::new(100, 64, 0, 1)),
        ]);
        let ips: Vec<_> = list.iter().map(|i| i.address.to_string()).collect();
        assert_eq!(ips, ["10.0.0.5", "192.168.1.20", "169.254.3.4"]);
    }

    #[test]
    fn the_real_machine_never_returns_a_public_address() {
        for i in private_interfaces() {
            assert!(is_private_lan_ipv4(i.address));
        }
    }
}

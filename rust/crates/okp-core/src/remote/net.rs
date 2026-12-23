//! Which addresses may talk to the server. The address decides who may knock,
//! never who is trusted.
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddressKind {
    Lan,
    /// The shared range 100.64/10 that overlay networks use.
    Overlay,
}

/// How a phone could reach this address, or `None` if it should not be offered.
pub fn address_kind(address: Ipv4Addr) -> Option<AddressKind> {
    if address.is_private() {
        Some(AddressKind::Lan)
    } else if is_shared(address) {
        Some(AddressKind::Overlay)
    } else {
        None
    }
}

fn is_shared(address: Ipv4Addr) -> bool {
    let [a, b, ..] = address.octets();
    a == 100 && (64..128).contains(&b)
}

pub(super) fn peer_allowed(peer: IpAddr) -> bool {
    let IpAddr::V4(peer) = peer.to_canonical() else {
        return peer.is_loopback();
    };
    peer.is_loopback() || peer.is_link_local() || address_kind(peer).is_some()
}

/// Whether a connection came in on a network the player offers to phones.
pub(super) fn own_allowed(own: IpAddr, offered: impl FnOnce() -> Vec<Ipv4Addr>) -> bool {
    let IpAddr::V4(own) = own.to_canonical() else {
        return own.is_loopback();
    };
    own.is_loopback() || own.is_link_local() || offered().contains(&own)
}

/// A page on the internet can point its own name at this machine. Only names
/// that public DNS cannot hold are accepted.
pub(super) fn host_allowed(host: &str) -> bool {
    let host = host.trim();
    if let Some(rest) = host.strip_prefix('[') {
        return rest.split_once(']').is_some_and(|(address, port)| {
            address.parse::<std::net::Ipv6Addr>().is_ok()
                && (port.is_empty() || port.strip_prefix(':').is_some_and(valid_port))
        });
    }
    let name = match host.split_once(':') {
        Some((name, port)) if valid_port(port) => name,
        Some(_) => return false,
        None => host,
    };
    if name.parse::<Ipv4Addr>().is_ok() {
        return true;
    }
    let name = name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase();
    name == "localhost"
        || name.strip_suffix(".local").is_some_and(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
}

fn valid_port(port: &str) -> bool {
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_private_and_overlay_peers_may_connect() {
        for peer in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.4.5",
            "169.254.7.7",
            "100.64.0.1",
            "100.127.255.254",
            "::1",
            "::ffff:192.168.4.5",
        ] {
            assert!(peer_allowed(peer.parse().unwrap()), "{peer}");
        }
        for peer in [
            "8.8.8.8",
            "172.15.0.1",
            "172.32.0.1",
            "192.169.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "0.0.0.0",
            "::ffff:8.8.8.8",
            "2001:db8::1",
            "fd00::1",
        ] {
            assert!(!peer_allowed(peer.parse().unwrap()), "{peer}");
        }
    }

    #[test]
    fn a_network_the_player_does_not_offer_gets_no_answer() {
        let offered = || vec!["192.168.4.5".parse().unwrap()];
        for own in [
            "127.0.0.1",
            "::1",
            "169.254.7.7",
            "192.168.4.5",
            "::ffff:192.168.4.5",
        ] {
            assert!(own_allowed(own.parse().unwrap(), offered), "{own}");
        }
        for own in ["10.8.0.2", "192.168.4.6", "100.64.0.1", "2001:db8::1"] {
            assert!(!own_allowed(own.parse().unwrap(), offered), "{own}");
        }
    }

    #[test]
    fn a_host_name_public_dns_can_hold_is_refused() {
        for host in [
            "okplayer.local",
            "OKPlayer.Local.:44650",
            "localhost",
            "localhost:1",
            "192.0.2.10",
            "192.0.2.10:44650",
            "[::1]:44650",
            "[fe80::1]",
        ] {
            assert!(host_allowed(host), "{host}");
        }
        for host in [
            "",
            ".local",
            "example.com",
            "okplayer.local.example.com",
            "192.0.2.10.example.com",
            "localhost.example.com",
            "okplayer.local:port",
            "okplayer.local:99999",
            "evil@okplayer.local",
            "[::1",
            "[okplayer.local]",
        ] {
            assert!(!host_allowed(host), "{host}");
        }
    }

    #[test]
    fn offered_addresses_name_the_way_to_reach_them() {
        let kind = |text: &str| address_kind(text.parse().unwrap());
        assert_eq!(kind("192.168.1.2"), Some(AddressKind::Lan));
        assert_eq!(kind("100.64.0.10"), Some(AddressKind::Overlay));
        assert_eq!(kind("127.0.0.1"), None);
        assert_eq!(kind("169.254.1.1"), None);
        assert_eq!(kind("8.8.8.8"), None);
    }
}

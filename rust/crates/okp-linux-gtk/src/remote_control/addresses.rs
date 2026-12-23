//! The IPv4 addresses a phone could reach this computer at.
use std::ffi::CStr;
use std::net::Ipv4Addr;
use std::path::Path;

/// Bridges and links that containers and virtual machines make. No phone is
/// behind them.
const VIRTUAL: [&str; 11] = [
    "docker", "br-", "veth", "virbr", "vnet", "podman", "cni", "flannel", "lxcbr", "lxdbr", "vmnet",
];

pub(crate) fn addresses() -> Vec<Ipv4Addr> {
    let mut found = Vec::new();
    for (name, address) in interfaces() {
        if offered(&name, Path::new("/sys/class/net"))
            && okp_core::remote::address_kind(address).is_some()
            && !found.contains(&address)
        {
            found.push(address);
        }
    }
    found
}

/// A bridge with a network card in it carries the computer's own address.
/// Without one it only joins guests.
fn offered(name: &str, sys: &Path) -> bool {
    if VIRTUAL.iter().any(|prefix| name.starts_with(prefix)) {
        return false;
    }
    let device = sys.join(name);
    if !device.join("bridge").exists() {
        return true;
    }
    std::fs::read_dir(device.join("brif"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|port| sys.join(port.file_name()).join("device").exists())
}

fn interfaces() -> Vec<(String, Ipv4Addr)> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `list` is a valid place for the pointer; a non-zero return leaves it unset.
    if unsafe { libc::getifaddrs(&raw mut list) } != 0 {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut next = list;
    // SAFETY: the entries form a null-terminated list that stays valid until `freeifaddrs`.
    while let Some(entry) = unsafe { next.as_ref() } {
        next = entry.ifa_next;
        let up = entry.ifa_flags & libc::IFF_UP as libc::c_uint != 0;
        let loopback = entry.ifa_flags & libc::IFF_LOOPBACK as libc::c_uint != 0;
        if !up || loopback || entry.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: `ifa_addr` is not null, and AF_INET says that it is a `sockaddr_in`.
        let address = unsafe {
            if i32::from((*entry.ifa_addr).sa_family) != libc::AF_INET {
                continue;
            }
            std::ptr::read_unaligned(entry.ifa_addr.cast::<libc::sockaddr_in>())
        };
        // SAFETY: `ifa_name` is a NUL-terminated string owned by the list.
        let name = unsafe { CStr::from_ptr(entry.ifa_name) }
            .to_string_lossy()
            .into_owned();
        found.push((name, Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr))));
    }
    // SAFETY: `list` came from `getifaddrs` and is freed once.
    unsafe { libc::freeifaddrs(list) };
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_bridges_are_left_out_and_a_bridge_over_a_card_stays() {
        let sys = tempfile::tempdir().unwrap();
        let make = |path: &str| std::fs::create_dir_all(sys.path().join(path)).unwrap();
        make("enp3s0/device");
        make("br0/bridge");
        make("br0/brif/enp3s0");
        make("lab0/bridge");
        make("lab0/brif/tap1");
        make("tap1");
        make("wg0");
        for name in ["enp3s0", "br0", "wg0"] {
            assert!(offered(name, sys.path()), "{name}");
        }
        for name in ["lab0", "docker0", "br-1a2b3c", "veth12", "virbr0"] {
            assert!(!offered(name, sys.path()), "{name}");
        }
    }

    #[test]
    fn every_reported_address_is_one_a_phone_may_use() {
        for address in addresses() {
            assert!(okp_core::remote::address_kind(address).is_some());
        }
    }
}

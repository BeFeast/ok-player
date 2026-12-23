//! Which Scribe server the player sends to, and how it proves who it is.
//!
//! The user enters the server once. A server on a private network that trusts its
//! LAN needs no token: the route pins the private address, and the client checks the
//! server's own answer before it sends anything. The token is never stored.
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::path::Path;

use serde::{Deserialize, Serialize};
use ureq::http::Uri;

const FILE: &str = "scribe-lan.json";
const MAX_FILE_BYTES: u64 = 2048;

/// The remembered server. `ip` is its private address, or empty when the last
/// accepted upload used a token.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ScribeRoute {
    pub server: String,
    #[serde(default)]
    pub ip: String,
}

impl ScribeRoute {
    /// The server used last, if the configuration directory has a readable one.
    #[must_use]
    pub fn load(directory: &Path) -> Option<Self> {
        let path = directory.join(FILE);
        let metadata = std::fs::symlink_metadata(&path).ok()?;
        if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
            return None;
        }
        let route: Self = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        route.server.starts_with("https://").then_some(route)
    }

    /// The server let this private network in before, so it needs no token now.
    #[must_use]
    pub fn trusts_this_network(&self) -> bool {
        self.ip.parse().is_ok_and(|ip: Ipv4Addr| ip.is_private())
    }

    /// Remember the server after it accepted an upload.
    pub fn save(&self, directory: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.persist(directory.join(FILE))?;
        Ok(())
    }

    /// The private address to pin for a request without a token. Blocking: it asks
    /// the system resolver, and falls back to the remembered address.
    #[must_use]
    pub fn trusted_ip(&self) -> Option<Ipv4Addr> {
        let uri: Uri = self.server.parse().ok()?;
        let port = uri.port_u16().unwrap_or(443);
        let resolved = (uri.host()?, port).to_socket_addrs().ok();
        match resolved {
            Some(addresses) => private_address(addresses.map(|address| address.ip())),
            None => self.ip.parse().ok().filter(Ipv4Addr::is_private),
        }
    }
}

/// Whether the server name leads anywhere. Blocking: it asks the system resolver.
#[must_use]
pub fn server_is_known(server: &str) -> bool {
    server.parse::<Uri>().is_ok_and(|uri| {
        let port = uri.port_u16().unwrap_or(443);
        uri.host().is_some_and(|host| {
            (host, port)
                .to_socket_addrs()
                .is_ok_and(|mut addresses| addresses.next().is_some())
        })
    })
}

/// Where a Scribe next to the user's own media server would be: `media.example.org`
/// gives `https://scribe.example.org`. Only a guess: ask it before offering it.
#[must_use]
pub fn server_beside(media_server: &str) -> Option<String> {
    let uri: Uri = media_server.trim().parse().ok()?;
    let host = uri.host()?;
    if host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
        return None;
    }
    let (_, domain) = host.split_once('.')?;
    // `example.org` itself has no neighbours that are surely the user's.
    domain
        .contains('.')
        .then(|| format!("https://scribe.{domain}"))
}

fn private_address(addresses: impl Iterator<Item = IpAddr>) -> Option<Ipv4Addr> {
    addresses
        .filter_map(|address| match address {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        })
        .find(Ipv4Addr::is_private)
}

/// What the user typed as an HTTPS origin: `scribe.example.org` and a pasted page of
/// the server both name the server. An unusable address comes back as typed, so the
/// client can refuse it with its own message.
#[must_use]
pub fn server_origin(typed: &str) -> String {
    let typed = typed.trim();
    let address = if typed.contains("://") {
        typed.to_owned()
    } else {
        format!("https://{typed}")
    };
    let page = address.split('#').next().unwrap_or_default();
    match page.parse::<Uri>() {
        Ok(uri) if uri.scheme_str() == Some("https") => uri
            .authority()
            .map_or_else(|| typed.to_owned(), |host| format!("https://{host}")),
        _ => typed.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_host_or_a_pasted_page_names_the_https_origin() {
        for typed in [
            "scribe.example.org",
            " https://scribe.example.org/ ",
            "https://scribe.example.org/#/transcript/41",
        ] {
            assert_eq!(server_origin(typed), "https://scribe.example.org");
        }
        assert_eq!(
            server_origin("scribe.example.org:8443"),
            "https://scribe.example.org:8443"
        );
        // Never upgraded or repaired: the client refuses it with its own message.
        assert_eq!(
            server_origin("http://scribe.example.org"),
            "http://scribe.example.org"
        );
    }

    #[test]
    fn a_neighbour_is_guessed_only_inside_the_users_own_domain() {
        for media in [
            "https://media.example.org",
            "http://media.example.org:8096/jf",
        ] {
            assert_eq!(
                server_beside(media).as_deref(),
                Some("https://scribe.example.org")
            );
        }
        for media in [
            "https://example.org",
            "http://192.168.7.7:8096",
            "http://[fd00::7]:8096",
            "http://media:8096",
            "",
        ] {
            assert_eq!(server_beside(media), None, "{media}");
        }
    }

    #[test]
    fn the_accepted_server_is_remembered_and_unusable_files_are_ignored() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("config");
        assert_eq!(ScribeRoute::load(&directory), None);
        let route = ScribeRoute {
            server: "https://scribe.example.org".to_owned(),
            ip: "192.168.7.20".to_owned(),
        };
        route.save(&directory).unwrap();
        assert_eq!(ScribeRoute::load(&directory), Some(route));
        for unusable in [
            r#"{"server":"http://scribe.example.org","ip":""}"#.to_owned(),
            "not json".to_owned(),
            format!(
                r#"{{"server":"https://scribe.example.org","ip":"{}"}}"#,
                "1".repeat(4096)
            ),
        ] {
            std::fs::write(directory.join(FILE), unusable).unwrap();
            assert_eq!(ScribeRoute::load(&directory), None);
        }
    }

    #[test]
    fn only_a_private_address_goes_without_a_token() {
        let route = |server: &str| ScribeRoute {
            server: server.to_owned(),
            ip: "192.168.7.20".to_owned(),
        };
        assert_eq!(
            route("https://10.1.2.3").trusted_ip(),
            Some(Ipv4Addr::new(10, 1, 2, 3))
        );
        // The remembered address does not stand in for a server that is public now.
        assert_eq!(route("https://203.0.113.9").trusted_ip(), None);
        assert_eq!(route("https://127.0.0.1").trusted_ip(), None);
    }
}

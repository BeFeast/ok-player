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

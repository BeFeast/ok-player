//! Local routing for one exact HTTPS origin. Only the destination
//! socket changes. ureq still supplies the original Host, SNI and TLS policy.
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;

const MAX_AGE: u64 = 7 * 24 * 60 * 60;
const RETRY: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
struct Saved {
    ip: Ipv4Addr,
    at: u64,
}

impl Saved {
    fn fresh(self, now: u64) -> bool {
        self.ip.is_private() && now.checked_sub(self.at).is_some_and(|age| age < MAX_AGE)
    }
}

/// Optional, per-profile route. Server UUIDs are public identifiers. They
/// distinguish two instances behind the same TLS terminator, never replace TLS.
#[derive(serde::Deserialize)]
pub(super) struct PreferredRoute {
    pub server: String,
    pub ip: Ipv4Addr,
    pub id: String,
}

// A damaged local preference must not prevent an unrelated login.
pub(super) fn optional_route<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PreferredRoute>, D::Error> {
    use serde::Deserialize;
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

impl PreferredRoute {
    pub(super) fn matches(&self, base: &str) -> bool {
        let Ok(uri) = base.parse::<Uri>() else {
            return false;
        };
        let Ok(target) = self.server.parse::<Uri>() else {
            return false;
        };
        self.ip.is_private()
            && origin(&uri).is_some()
            && origin(&target) == origin(&uri)
            && uri.path_and_query() == target.path_and_query()
            && uuid::Uuid::parse_str(&self.id).is_ok_and(|id| !id.is_nil())
    }

    pub(super) fn accepts(&self, public: &serde_json::Value) -> bool {
        public["Id"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.eq_ignore_ascii_case(&self.id))
    }
}

#[derive(Default)]
struct State {
    preferred: Option<Ipv4Addr>,
    saved: Option<Saved>,
    candidate: Option<Ipv4Addr>,
    retry_after: Option<Instant>,
}

#[derive(Clone)]
pub(crate) struct LanResolver {
    origin: Option<[u8; 32]>,
    state: Arc<Mutex<State>>,
}

impl std::fmt::Debug for LanResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LanResolver")
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn origin(uri: &Uri) -> Option<[u8; 32]> {
    let host = uri.host()?;
    if uri.scheme_str() != Some("https")
        || host.eq_ignore_ascii_case("localhost")
        || host.starts_with('[')
        || host.parse::<IpAddr>().is_ok()
    {
        return None;
    }
    let port = uri.port_u16().unwrap_or(443);
    Some(Sha256::digest(format!("https://{}:{port}", host.to_ascii_lowercase())).into())
}

impl LanResolver {
    /// A separate service can opt in to a single private socket while retaining
    /// the original HTTPS name for both TLS verification and the Host header.
    pub(crate) fn pinned(uri: &Uri, ip: Ipv4Addr) -> Option<Self> {
        let resolver = Self::new(uri);
        if resolver.origin.is_none() || !ip.is_private() {
            return None;
        }
        resolver.prefer(ip);
        Some(resolver)
    }

    pub(super) fn new(uri: &Uri) -> Self {
        Self {
            origin: origin(uri),
            state: Arc::default(),
        }
    }

    pub(super) fn prefer(&self, ip: Ipv4Addr) {
        self.state.lock().unwrap().preferred = Some(ip);
    }

    pub(super) fn preferred(&self) -> bool {
        self.state.lock().unwrap().preferred.is_some()
    }

    // One bounded cache entry. It contains no login, URL, path or token.
    pub(super) fn restore(&self, encoded: Option<&str>) {
        let Some(encoded) = encoded.filter(|v| v.len() == 60) else {
            return;
        };
        let Ok(bytes) = STANDARD.decode(encoded) else {
            return;
        };
        if bytes.len() != 44 || self.origin.as_ref().map(|o| &o[..]) != Some(&bytes[..32]) {
            return;
        }
        let saved = Saved {
            ip: Ipv4Addr::new(bytes[32], bytes[33], bytes[34], bytes[35]),
            at: u64::from_be_bytes(bytes[36..44].try_into().unwrap()),
        };
        if saved.fresh(now()) {
            self.state.lock().unwrap().saved = Some(saved);
        }
    }

    // Called only after a validated HTTPS login. Using the fallback must
    // never renew the timestamp of an old DNS answer.
    pub(super) fn authenticated(&self) -> Option<String> {
        let origin = self.origin?;
        let mut state = self.state.lock().unwrap();
        if let Some(ip) = state.candidate.take() {
            state.saved = Some(Saved { ip, at: now() });
        }
        let saved = state.saved.filter(|s| s.fresh(now()))?;
        let mut bytes = origin.to_vec();
        bytes.extend(saved.ip.octets());
        bytes.extend(saved.at.to_be_bytes());
        Some(STANDARD.encode(bytes))
    }

    /// Where a connection to the server goes that is not a request: to the same place as those.
    pub(super) fn addresses(&self, uri: &Uri) -> Option<Vec<SocketAddr>> {
        let port = uri.port_u16().unwrap_or(match uri.scheme_str() {
            Some("https") => 443,
            _ => 80,
        });
        let host = uri.host()?.trim_matches(['[', ']']);
        let found = self.lookup(uri, false, || {
            let mut addresses = self.empty();
            let found = std::net::ToSocketAddrs::to_socket_addrs(&(host, port))?;
            for address in found.take(16) {
                addresses.push(address);
            }
            Ok(addresses)
        });
        Some(found.ok()?.iter().copied().collect())
    }

    fn lookup(
        &self,
        uri: &Uri,
        proxy: bool,
        dns: impl FnOnce() -> Result<ResolvedSocketAddrs, ureq::Error>,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        if proxy || self.origin.is_none() || origin(uri) != self.origin {
            return dns();
        }
        let socket = |ip: Ipv4Addr| {
            let mut addrs = self.empty();
            addrs.push(SocketAddr::new(ip.into(), uri.port_u16().unwrap_or(443)));
            addrs
        };
        {
            let state = self.state.lock().unwrap();
            if let Some(ip) = state.preferred {
                return Ok(socket(ip));
            }
            if state.retry_after.is_some_and(|t| Instant::now() < t)
                && let Some(saved) = state.saved.filter(|s| s.fresh(now()))
            {
                return Ok(socket(saved.ip));
            }
        }
        let result = dns();
        let mut state = self.state.lock().unwrap();
        state.candidate = None;
        match result {
            Ok(addrs) => {
                state.retry_after = None;
                // With several candidates we cannot know which one connected.
                if addrs.len() == 1
                    && let IpAddr::V4(ip) = addrs[0].ip()
                    && ip.is_private()
                {
                    state.candidate = Some(ip);
                } else {
                    state.saved = None;
                }
                Ok(addrs)
            }
            Err(error) => {
                let Some(saved) = state.saved.filter(|s| s.fresh(now())) else {
                    return Err(error);
                };
                state.retry_after = Some(Instant::now() + RETRY);
                Ok(socket(saved.ip))
            }
        }
    }
}

impl Resolver for LanResolver {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        self.lookup(uri, config.proxy().is_some(), || {
            DefaultResolver::default().resolve(uri, config, timeout)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_route_does_not_block_either_login_method() {
        use super::super::Action;
        for action in ["connect", "login"] {
            let mut value = serde_json::json!({
                "action":action, "server":"media.example.org",
                "route":{"server":"https://media.example.org", "ip":"bad", "id":"bad"}
            });
            if action == "login" {
                value["username"] = "example".into();
                value["password"] = "".into();
            }
            assert!(matches!(
                serde_json::from_value(value),
                Ok(Action::Connect { route: None, .. } | Action::Login { route: None, .. })
            ));
        }
    }

    #[test]
    fn preferred_route_is_private_and_bound_to_one_https_server() {
        let mut route = PreferredRoute {
            server: "https://media.example.org/films".into(),
            ip: address(),
            id: "e66f597058d44db396b6a36ef1401c7e".into(),
        };
        assert!(route.matches("https://MEDIA.example.org:443/films"));
        assert!(route.accepts(&serde_json::json!({"Id":route.id})));
        assert!(!route.accepts(&serde_json::json!({"Id":"other"})));
        assert!(!route.accepts(&serde_json::json!({})));
        for base in [
            "http://media.example.org/films",
            "https://media.example.org/other",
            "https://media.example.org:8443/films",
            "https://other.example.org/films",
        ] {
            assert!(!route.matches(base));
        }
        route.ip = Ipv4Addr::LOCALHOST;
        assert!(!route.matches(&route.server));
        route.ip = Ipv4Addr::new(203, 0, 113, 2);
        assert!(!route.matches(&route.server));
    }

    #[test]
    fn explicit_route_uses_the_lan_even_when_dns_would_return_a_public_address() {
        let uri: Uri = "https://media.example.org".parse().unwrap();
        let resolver = LanResolver::new(&uri);
        resolver.prefer(address());
        let addrs = resolver
            .lookup(&uri, false, || panic!("public DNS"))
            .unwrap();
        assert_eq!(addrs[0], SocketAddr::new(address().into(), 443));
        assert!(resolver.authenticated().is_none());
        let down = || Err(ureq::Error::HostNotFound);
        assert!(resolver.lookup(&uri, true, down).is_err());
        assert!(
            resolver
                .lookup(&"https://other.example.org".parse().unwrap(), false, down)
                .is_err()
        );
    }

    fn address() -> Ipv4Addr {
        Ipv4Addr::new(192, 168, 3, 4)
    }

    fn hint() -> (Uri, String) {
        let uri: Uri = "https://media.example.org:8920/jf".parse().unwrap();
        let resolver = LanResolver::new(&uri);
        let mut answer = resolver.empty();
        answer.push(SocketAddr::new(address().into(), 8920));
        resolver.lookup(&uri, false, || Ok(answer)).unwrap();
        assert!(
            resolver
                .lookup(&uri, false, || Err(ureq::Error::HostNotFound))
                .is_err()
        );
        let mut answer = resolver.empty();
        answer.push(SocketAddr::new(address().into(), 8920));
        resolver.lookup(&uri, false, || Ok(answer)).unwrap();
        let saved = resolver.authenticated().unwrap();
        (uri, saved)
    }

    #[test]
    fn dns_outage_reuses_authenticated_socket_only_for_original_https_host_and_port() {
        let (uri, saved) = hint();
        let resolver = LanResolver::new(&uri);
        resolver.restore(Some(&saved));
        let down = || Err(ureq::Error::HostNotFound);
        assert!(resolver.lookup(&uri, true, down).is_err());
        let answer = resolver.lookup(&uri, false, down).unwrap();
        assert_eq!(answer[0], SocketAddr::new(address().into(), 8920));
        assert_eq!(resolver.authenticated().unwrap(), saved);
        assert_eq!(
            resolver
                .lookup(&uri, false, || panic!("repeated DNS timeout"))
                .unwrap()[0],
            answer[0]
        );
        for other in [
            "http://media.example.org:8920",
            "https://media.example.org",
            "https://other.example.org:8920",
        ] {
            let other: Uri = other.parse().unwrap();
            assert!(resolver.lookup(&other, false, down).is_err());
            let second = LanResolver::new(&other);
            second.restore(Some(&saved));
            assert!(second.lookup(&other, false, down).is_err());
        }
    }

    #[test]
    fn expired_future_or_non_private_addresses_never_replace_dns() {
        let (uri, saved) = hint();
        for (ip, at) in [
            (address(), now() - MAX_AGE),
            (address(), now() + 900),
            (Ipv4Addr::LOCALHOST, now()),
            (Ipv4Addr::new(203, 0, 113, 2), now()),
        ] {
            let mut bytes = STANDARD.decode(&saved).unwrap();
            bytes[32..36].copy_from_slice(&ip.octets());
            bytes[36..].copy_from_slice(&at.to_be_bytes());
            let resolver = LanResolver::new(&uri);
            resolver.restore(Some(&STANDARD.encode(bytes)));
            assert!(
                resolver
                    .lookup(&uri, false, || Err(ureq::Error::HostNotFound))
                    .is_err()
            );
        }
        let resolver = LanResolver::new(&uri);
        resolver.restore(Some(&saved));
        let mut refreshed = resolver.empty();
        refreshed.push(SocketAddr::new(Ipv4Addr::new(192, 168, 3, 8).into(), 8920));
        let current = resolver.lookup(&uri, false, || Ok(refreshed)).unwrap();
        assert_ne!(current[0].ip(), IpAddr::V4(address()));
        assert_ne!(resolver.authenticated().unwrap(), saved);
    }
}

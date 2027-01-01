//! The HTTP agents that ask YouTube and its picture servers.
//!
//! A build for tests reaches only this computer with them. Any other name is not found there, so a
//! test that opens a YouTube address, or is given one by a made-up extractor, sends nothing out. The
//! `loopback-fixtures` feature comes with the dev-dependencies, and the player is built without it.
use ureq::Agent;
use ureq::config::Config;

/// An agent with this configuration.
#[cfg(not(any(test, feature = "loopback-fixtures")))]
#[must_use]
pub fn agent(config: Config) -> Agent {
    Agent::new_with_config(config)
}

/// An agent with this configuration that finds only this computer.
#[cfg(any(test, feature = "loopback-fixtures"))]
#[must_use]
pub fn agent(config: Config) -> Agent {
    use ureq::unversioned::transport::DefaultConnector;
    Agent::with_parts(config, DefaultConnector::default(), fixtures::OnlyHere)
}

#[cfg(any(test, feature = "loopback-fixtures"))]
mod fixtures {
    use ureq::config::Config;
    use ureq::http::Uri;
    use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
    use ureq::unversioned::transport::NextTimeout;

    #[derive(Debug)]
    pub(super) struct OnlyHere;

    impl Resolver for OnlyHere {
        fn resolve(
            &self,
            uri: &Uri,
            config: &Config,
            timeout: NextTimeout,
        ) -> Result<ResolvedSocketAddrs, ureq::Error> {
            if matches!(uri.host(), Some("127.0.0.1" | "localhost" | "[::1]")) {
                DefaultResolver::default().resolve(uri, config, timeout)
            } else {
                Err(ureq::Error::HostNotFound)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    #[test]
    fn a_test_reaches_this_computer_and_nothing_else() {
        let agent = super::agent(ureq::Agent::config_builder().build());
        for outside in [
            "https://www.youtube.com/oembed",
            "https://i.ytimg.com/vi/fixture0001/mqdefault.jpg",
            "http://192.0.2.1/",
        ] {
            let answer = agent.get(outside).call();
            assert!(
                matches!(answer, Err(ureq::Error::HostNotFound)),
                "{outside}: {answer:?}"
            );
        }
        let here = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/", here.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut viewer, _) = here.accept().unwrap();
            let _ = viewer.read(&mut [0; 1024]);
            let answer = b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
            viewer.write_all(answer).unwrap();
        });
        assert_eq!(agent.get(&address).call().unwrap().status(), 204);
        server.join().unwrap();
    }
}

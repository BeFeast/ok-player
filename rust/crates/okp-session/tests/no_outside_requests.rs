//! The tests here link the session as an ordinary library, without its own `cfg(test)`. Opening a
//! YouTube address still must not ask the real YouTube for the title: the request ends in the double
//! of `okp-core`, which comes with the `loopback-fixtures` feature of the dev-dependencies.
#![cfg(unix)]

mod common;

use common::{engine_lock, headless_config, wait_for};
use okp_core::url_resolver::UrlResolverMode;
use okp_core::youtube_access::titles_asked;
use okp_session::Session;
use okp_session::protocol::{Command, DispatchResult, MediaSource, SourceKind};
use okp_test_fixtures::unique_temp_dir;

#[test]
fn the_title_of_a_youtube_address_is_never_asked_from_the_real_youtube() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-no-outside-requests");
    let tool = root.path().join("yt-dlp");
    okp_test_fixtures::write_executable(&tool, "#!/bin/sh\nexit 1\n");
    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    assert_eq!(
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::Executable,
            executable: Some(tool.to_string_lossy().into_owned()),
            timeout_ms: None,
        }),
        DispatchResult::Applied {}
    );
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: MediaSource {
                kind: SourceKind::Url,
                location: "https://www.youtube.com/watch?v=NoRequest02".to_owned(),
                path_bytes: None,
            },
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(wait_for(|| {
        titles_asked().iter().any(|id| id == "NoRequest02")
    }));
}

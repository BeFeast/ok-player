//! `SessionUrlResolver` driven the way a shell with its own engine drives it (Linux GTK,
//! #993): the Open URL surface asks what to show and what a submitted text does, and a
//! resolution runs off the shell's thread and is drained on its own tick. A fake `yt-dlp`
//! stands in for the real tool.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use okp_core::url_resolver::{OpenUrlPlan, UrlResolverMode};
use okp_core::youtube_open;
use okp_session::url_resolve::{ResolveCompletion, SessionUrlResolver};
use okp_test_fixtures::unique_temp_dir;

const YOUTUBE: &str = "https://www.youtube.com/watch?v=fixture01";
const X_POST: &str = "https://x.com/someone/status/1234567890";
const DIRECT: &str = "https://cdn.example.test/clip.mp4";

fn fake_yt_dlp(dir: &Path, script: &str) -> PathBuf {
    let path = dir.join("yt-dlp");
    fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn resolver(mode: UrlResolverMode, executable: Option<&Path>) -> SessionUrlResolver {
    let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
    resolver
        .configure(
            mode,
            executable.map(|path| path.to_string_lossy().into_owned()),
            Some(5_000),
        )
        .unwrap();
    resolver
}

/// Poll like the shell's tick until the resolution finished.
fn settle(resolver: &mut SessionUrlResolver) -> Option<ResolveCompletion> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(done) = resolver.poll() {
            return Some(done);
        }
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn without_yt_dlp_open_url_says_so_and_page_urls_get_the_notice() {
    let resolver = resolver(UrlResolverMode::Missing, None);
    let state = resolver.open_url_state();
    assert!(!state.yt_dlp_available);
    assert_eq!(state.yt_dlp_hint, youtube_open::youtube_support_hint(false));
    assert_eq!(state.placeholder, "https://example.com/video.mkv");

    for page in [YOUTUBE, X_POST] {
        assert_eq!(
            resolver.plan_open_url(page),
            OpenUrlPlan::ToolingMissing {
                url: page.to_owned(),
                message: youtube_open::tooling_missing_notice(),
            },
            "{page}"
        );
    }
    assert_eq!(
        resolver.plan_open_url(&format!("  {DIRECT}\n")),
        OpenUrlPlan::PlayDirect {
            url: DIRECT.to_owned()
        },
        "a stream URL plays straight through the engine, trimmed"
    );
    assert_eq!(
        resolver.plan_open_url("not a stream"),
        OpenUrlPlan::Invalid {
            message: "Enter a valid stream URL".to_owned()
        }
    );
}

#[test]
fn with_yt_dlp_page_urls_resolve_off_the_shells_thread() {
    let dir = unique_temp_dir("okp-url-resolve-shell");
    let tool = fake_yt_dlp(
        dir.path(),
        r#"printf '{"title":"Fixture YouTube","duration":120,"is_live":false,"url":"http://127.0.0.1:9/video.mp4"}'"#,
    );
    let mut resolver = resolver(UrlResolverMode::Executable, Some(&tool));
    let state = resolver.open_url_state();
    assert!(state.yt_dlp_available);
    assert_eq!(state.yt_dlp_hint, youtube_open::youtube_support_hint(true));
    assert_eq!(
        resolver.plan_open_url(YOUTUBE),
        OpenUrlPlan::PlayResolved {
            url: YOUTUBE.to_owned()
        }
    );

    let executable = resolver.discover().expect("the configured tool is found");
    assert_eq!(executable, tool);
    resolver.start(executable, YOUTUBE.to_owned(), Some(12.0), 7);
    assert!(resolver.is_resolving());
    let done = settle(&mut resolver).expect("the resolution finishes");
    assert!(!resolver.is_resolving());
    assert_eq!(done.original_url, YOUTUBE);
    assert_eq!(done.resume_from, Some(12.0));
    assert_eq!(done.request_id, 7);
    let stream = done.outcome.expect("the fake tool resolves the page");
    assert_eq!(stream.media_url, "http://127.0.0.1:9/video.mp4");
    assert_eq!(stream.title.as_deref(), Some("Fixture YouTube"));
}

#[test]
fn a_canceled_resolution_never_comes_back() {
    let dir = unique_temp_dir("okp-url-resolve-shell-cancel");
    let tool = fake_yt_dlp(
        dir.path(),
        r#"sleep 1; printf '{"title":"Late","url":"http://127.0.0.1:9/late.mp4"}'"#,
    );
    let mut resolver = resolver(UrlResolverMode::Executable, Some(&tool));
    resolver.start(tool, YOUTUBE.to_owned(), None, 1);
    resolver.cancel();
    assert!(!resolver.is_resolving());
    std::thread::sleep(Duration::from_millis(1_500));
    assert!(
        resolver.poll().is_none(),
        "a late completion of a canceled job is dropped"
    );
}

//! The first Open URL on a fresh profile of a host without a system `yt-dlp`
//! (#1230). The Linux AppImage bundles neither `yt-dlp` nor Deno, so the
//! shell turns the player's own copies on; an open that arrives while they are
//! still being installed waits for them instead of being refused.
//!
//! This file runs as its own process with `PATH` pointed at an empty folder,
//! and `HOME` at the same folder, so discovery sees a host without `yt-dlp`
//! whatever the test machine has.
#![cfg(unix)]

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use okp_core::managed_tools::{DirectoryRelease, ManagedTool, Packaging, ReleaseSource, ToolSpec};
use okp_core::sha256sums::sha256_hex;
use okp_core::url_resolver::{OpenUrlPlan, UrlResolveError, UrlResolverMode};
use okp_core::youtube_open;
use okp_session::status::UrlOpenStep;
use okp_session::url_resolve::{ResolveCompletion, SessionUrlResolver};
use okp_test_fixtures::unique_temp_dir;
use tempfile::TempDir;

const YOUTUBE: &str = "https://www.youtube.com/watch?v=fixture01";

/// Point `PATH` at an empty folder once, before any test discovers a tool.
fn host_without_yt_dlp() {
    static EMPTY: OnceLock<TempDir> = OnceLock::new();
    EMPTY.get_or_init(|| {
        let dir = unique_temp_dir("okp-no-system-tools");
        // SAFETY: every test in this process calls this first and sets the
        // same values under the `OnceLock`; nothing reads `PATH` or `HOME`
        // before it. On macOS discovery also searches `$HOME/.local/bin`, so
        // `HOME` points at the same empty folder.
        unsafe {
            std::env::set_var("PATH", dir.path());
            std::env::set_var("HOME", dir.path());
        }
        dir
    });
}

fn supported() -> bool {
    ToolSpec::yt_dlp().is_some()
}

/// A release folder laid out as the official releases name their files:
/// a `yt-dlp` that resolves every page to a fixed stream and logs its runs,
/// and a Deno that only exits.
fn release_folder(root: &Path, log: &Path) -> PathBuf {
    release_folder_with(root, log, "echo 2026.12.15")
}

/// [`release_folder`] whose `yt-dlp --version` runs `version` instead.
fn release_folder_with(root: &Path, log: &Path, version: &str) -> PathBuf {
    let dir = root.join("release");
    fs::create_dir_all(&dir).unwrap();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$*\" in *--version*) {version}; exit 0;; *--flat-playlist*) echo '{{\"entries\":[{{\"id\":\"fixture0001\",\"title\":\"First\"}}]}}'; exit 0;; esac\nprintf '{{\"title\":\"Managed fixture\",\"duration\":120,\"is_live\":false,\"url\":\"http://127.0.0.1:9/managed.mp4\"}}'\n",
        log.display()
    );
    let spec = ToolSpec::yt_dlp().expect("yt-dlp release");
    let asset = match spec.packaging {
        Packaging::ZipDir { entry } => zip_with(entry, script.as_bytes(), 0o755),
        _ => script.into_bytes(),
    };
    fs::write(
        dir.join("SHA2-256SUMS"),
        format!("{}  {}\n", sha256_hex(&asset), spec.asset),
    )
    .unwrap();
    fs::write(dir.join(spec.asset), &asset).unwrap();
    if let Some(deno) = ToolSpec::deno() {
        let archive = zip_with("deno", b"#!/bin/sh\nexit 0\n", 0o755);
        fs::write(
            dir.join(format!("{}.sha256sum", deno.asset)),
            format!("{}  {}\n", sha256_hex(&archive), deno.asset),
        )
        .unwrap();
        fs::write(dir.join(deno.asset), archive).unwrap();
    }
    dir
}

fn zip_with(entry: &str, bytes: &[u8], mode: u32) -> Vec<u8> {
    let mut buffer = io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        writer
            .start_file(
                entry,
                zip::write::SimpleFileOptions::default().unix_permissions(mode),
            )
            .unwrap();
        writer.write_all(bytes).unwrap();
        writer.finish().unwrap();
    }
    buffer.into_inner()
}

/// A release that holds every download until the test opens the gate, as a
/// slow first download does.
struct GatedRelease {
    inner: DirectoryRelease,
    gate: Arc<(Mutex<bool>, Condvar)>,
}

impl ReleaseSource for GatedRelease {
    fn fetch(&self, base_url: &str, name: &str, limit: u64) -> io::Result<Vec<u8>> {
        let (open, changed) = &*self.gate;
        let mut open = open.lock().unwrap();
        while !*open {
            open = changed.wait(open).unwrap();
        }
        drop(open);
        self.inner.fetch(base_url, name, limit)
    }
}

fn open_gate(gate: &Arc<(Mutex<bool>, Condvar)>) {
    let (open, changed) = &**gate;
    *open.lock().unwrap() = true;
    changed.notify_all();
}

/// The resolver as the Linux shell configures it on a fresh profile.
fn fresh_profile(
    data_dir: &Path,
    source: Arc<dyn ReleaseSource + Send + Sync>,
) -> SessionUrlResolver {
    let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
    resolver
        .configure(UrlResolverMode::System, None, Some(5_000))
        .unwrap();
    resolver.set_data_dir(Some(data_dir.to_path_buf()));
    resolver.set_release_source(source);
    resolver.configure_access(false, true);
    resolver
}

fn settle(resolver: &mut SessionUrlResolver, within: Duration) -> Option<ResolveCompletion> {
    let deadline = Instant::now() + within;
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
fn without_the_managed_copy_a_host_without_yt_dlp_cannot_open_youtube() {
    // Negative control: what the AppImage from main did before #1230.
    host_without_yt_dlp();
    let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
    resolver
        .configure(UrlResolverMode::System, None, None)
        .unwrap();
    let state = resolver.open_url_state();
    assert!(!state.yt_dlp_available, "{state:?}");
    assert_eq!(state.yt_dlp_hint, youtube_open::youtube_support_hint(false));
    assert!(!resolver.resolver_expected());
    assert_eq!(
        resolver.plan_open_url(YOUTUBE),
        OpenUrlPlan::ToolingMissing {
            url: YOUTUBE.to_owned(),
            message: youtube_open::tooling_missing_notice(),
        }
    );
    // The same holds when the copies are on but nowhere to install them.
    resolver.configure_access(false, true);
    assert!(!resolver.open_url_state().yt_dlp_available);
}

#[test]
fn the_first_open_waits_for_the_first_install_and_then_plays() {
    host_without_yt_dlp();
    if !supported() {
        return;
    }
    let root = unique_temp_dir("okp-managed-first-open");
    let log = root.path().join("runs.log");
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let data_dir = root.path().join("data");
    let mut resolver = fresh_profile(
        &data_dir,
        Arc::new(GatedRelease {
            inner: DirectoryRelease::new(release_folder(root.path(), &log)),
            gate: Arc::clone(&gate),
        }),
    );

    // While the download runs, Open URL accepts the page and says why.
    assert!(resolver.installing_managed_tools());
    assert!(resolver.discover().is_none());
    let state = resolver.open_url_state();
    assert!(state.yt_dlp_available, "{state:?}");
    assert_eq!(
        state.yt_dlp_hint,
        youtube_open::youtube_support_preparing_hint()
    );
    assert_eq!(
        resolver.plan_open_url(YOUTUBE),
        OpenUrlPlan::PlayResolved {
            url: YOUTUBE.to_owned()
        }
    );

    resolver.start_when_ready(YOUTUBE.to_owned(), Some(3.0), 11);
    assert!(resolver.is_resolving());
    assert!(
        settle(&mut resolver, Duration::from_millis(300)).is_none(),
        "the open waits while the install runs"
    );
    assert_eq!(
        resolver.open_progress_step(),
        Some(UrlOpenStep::InstallingTools {})
    );
    assert_eq!(
        resolver.open_progress_label().as_deref(),
        Some("Downloading yt-dlp and Deno for the first web link…")
    );
    assert!(!log.exists(), "nothing ran yet");

    open_gate(&gate);
    let done = settle(&mut resolver, Duration::from_secs(20)).expect("the open finishes");
    assert_eq!(done.original_url, YOUTUBE);
    assert_eq!(done.resume_from, Some(3.0));
    assert_eq!(done.request_id, 11);
    let stream = done.outcome.expect("the managed yt-dlp resolves the page");
    assert_eq!(stream.media_url, "http://127.0.0.1:9/managed.mp4");
    assert!(!resolver.is_resolving());
    assert_eq!(
        resolver.open_progress_step(),
        Some(UrlOpenStep::OpeningStream {})
    );
    assert_eq!(
        resolver.open_progress_label().as_deref(),
        Some("Opening the stream…")
    );

    // The page resolved through the player's own copy, after its warm-up,
    // and the install also brought the Deno it runs YouTube's JavaScript with.
    let managed = resolver.discover().expect("the managed copy is found");
    assert!(managed.starts_with(&data_dir), "{}", managed.display());
    if ToolSpec::deno().is_some() {
        let deno = resolver.managed_js_runtime().expect("deno installed");
        assert!(deno.starts_with(&data_dir));
    }
    let runs = fs::read_to_string(&log).unwrap();
    let runs: Vec<&str> = runs.lines().collect();
    assert_eq!(runs.first().copied(), Some("--version"), "{runs:?}");
    assert!(
        runs.iter().any(|run| run.contains("--dump-single-json")),
        "{runs:?}"
    );
    assert!(!resolver.installing_managed_tools());
    assert_eq!(
        resolver.open_url_state().yt_dlp_hint,
        youtube_open::youtube_support_hint(true)
    );

    // A later open starts at once.
    resolver.start_when_ready(YOUTUBE.to_owned(), None, 12);
    let again = settle(&mut resolver, Duration::from_secs(10)).expect("second open");
    assert!(again.outcome.is_ok());
}

#[test]
fn the_first_open_waits_for_the_yt_dlp_warm_up() {
    check_first_warm_up(false);
}

#[test]
fn an_open_queued_before_download_waits_for_the_yt_dlp_warm_up() {
    check_first_warm_up(true);
}

fn check_first_warm_up(queued: bool) {
    // The first `--version` of a fresh copy takes seconds on macOS; the open
    // must not pay that wait on top of its own run (#1250).
    host_without_yt_dlp();
    if !supported() {
        return;
    }
    let root = unique_temp_dir("okp-managed-warm-up-wait");
    let log = root.path().join("runs.log");
    let release = root.path().join("release-warm-up");
    // PATH is deliberately empty. Bound the child even if the test panics.
    let version = format!(
        "n=0; while [ ! -f '{}' ]; do n=$((n+1)); [ $n -lt 1000 ] || exit 1; /bin/sleep 0.02 || exit 1; done; echo warmed >> '{}'",
        release.display(),
        log.display()
    );
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let mut resolver = fresh_profile(
        &root.path().join("data"),
        Arc::new(GatedRelease {
            inner: DirectoryRelease::new(release_folder_with(root.path(), &log, &version)),
            gate: Arc::clone(&gate),
        }),
    );
    if queued {
        resolver.start_when_ready(YOUTUBE.to_owned(), None, 21);
    }
    open_gate(&gate);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(&log)
        .unwrap_or_default()
        .contains("--version")
        || (ToolSpec::deno().is_some() && resolver.managed_js_runtime().is_none())
    {
        assert!(
            Instant::now() < deadline,
            "warm-up did not reach the barrier"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // Both files are discoverable. Exercise both the immediate start and
    // the poll of an open that arrived before the download.
    assert!(resolver.discover().is_some());
    if !queued {
        resolver.start_when_ready(YOUTUBE.to_owned(), None, 21);
    }
    let early = settle(&mut resolver, Duration::from_millis(200));
    let step = resolver.open_progress_step();
    let preparing = resolver.open_url_state().yt_dlp_hint;
    let installing = resolver.installing_managed_tools();
    resolver.prefetch(Some("https://youtu.be/fixture0002"));
    let prefetched = resolver.dialog_prefetch_url().is_some();
    fs::write(&release, b"go").unwrap();
    resolver.wait_for_managed_update();
    let premature = early.is_some();
    let done = early
        .or_else(|| settle(&mut resolver, Duration::from_secs(20)))
        .expect("the open finishes");
    assert!(done.outcome.is_ok(), "{:?}", done.outcome.err());
    let runs = fs::read_to_string(&log).unwrap();
    let runs: Vec<&str> = runs.lines().collect();
    let warmed = runs.iter().position(|run| *run == "warmed");
    let resolved = runs
        .iter()
        .position(|run| run.contains("--dump-single-json"));
    assert!(
        warmed.is_some() && resolved.is_some() && warmed < resolved,
        "the open resolved before the warm-up finished: {runs:?}"
    );
    assert!(installing && !premature && !prefetched, "{runs:?}");
    assert_eq!(step, Some(UrlOpenStep::InstallingTools {}));
    assert_eq!(preparing, youtube_open::youtube_support_preparing_hint());
    assert_eq!(done.request_id, 21);
    assert!(!resolver.installing_managed_tools());
}

#[test]
fn an_update_of_installed_tools_does_not_delay_the_open() {
    host_without_yt_dlp();
    if !supported() {
        return;
    }
    let root = unique_temp_dir("okp-managed-existing");
    let log = root.path().join("runs.log");
    let data = root.path().join("data");
    let inner = DirectoryRelease::new(release_folder(root.path(), &log));
    for spec in [ToolSpec::yt_dlp(), ToolSpec::deno()].into_iter().flatten() {
        // A valid installation old enough to trigger a fresh update check.
        ManagedTool::new(&data, spec).update(&inner, 1).unwrap();
    }
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let mut resolver = fresh_profile(
        &data,
        Arc::new(GatedRelease {
            inner,
            gate: Arc::clone(&gate),
        }),
    );
    resolver.start_when_ready(YOUTUBE.to_owned(), None, 22);
    let done = settle(&mut resolver, Duration::from_secs(5));
    open_gate(&gate);
    resolver.wait_for_managed_update();
    let done = done.expect("a ready installation must not wait for an update");
    assert_eq!(done.request_id, 22);
    assert!(done.outcome.is_ok());
}

#[test]
fn a_failed_first_install_reports_the_missing_tool() {
    host_without_yt_dlp();
    if !supported() {
        return;
    }
    let root = unique_temp_dir("okp-managed-install-fails");
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    // An empty folder: every download fails, as offline.
    let empty = root.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    let mut resolver = fresh_profile(
        &root.path().join("data"),
        Arc::new(GatedRelease {
            inner: DirectoryRelease::new(empty),
            gate: Arc::clone(&gate),
        }),
    );
    resolver.start_when_ready(YOUTUBE.to_owned(), None, 5);
    assert!(resolver.is_resolving());
    open_gate(&gate);
    let done = settle(&mut resolver, Duration::from_secs(10)).expect("the open ends");
    assert_eq!(done.request_id, 5);
    assert!(
        matches!(done.outcome, Err(UrlResolveError::ToolMissing)),
        "{:?}",
        done.outcome.err()
    );
    assert_eq!(resolver.open_progress_step(), None);
    assert_eq!(resolver.open_progress_label(), None);
    assert!(!resolver.is_resolving());
    assert!(!resolver.open_url_state().yt_dlp_available);
}

#[test]
fn a_canceled_wait_never_starts_a_run() {
    host_without_yt_dlp();
    if !supported() {
        return;
    }
    let root = unique_temp_dir("okp-managed-wait-cancel");
    let log = root.path().join("runs.log");
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let mut resolver = fresh_profile(
        &root.path().join("data"),
        Arc::new(GatedRelease {
            inner: DirectoryRelease::new(release_folder(root.path(), &log)),
            gate: Arc::clone(&gate),
        }),
    );
    resolver.start_when_ready(YOUTUBE.to_owned(), None, 1);
    resolver.cancel();
    assert!(!resolver.is_resolving());
    open_gate(&gate);
    resolver.wait_for_managed_update();
    assert!(resolver.poll().is_none());
    let runs = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        !runs.contains("--dump-single-json"),
        "a canceled open never resolves: {runs}"
    );
}

#[test]
fn playlist_open_waits_for_managed_tools_and_then_expands_before_stream_resolution() {
    host_without_yt_dlp();
    if !supported() {
        return;
    }
    let root = unique_temp_dir("okp-managed-first-playlist");
    let log = root.path().join("runs.log");
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let mut resolver = fresh_profile(
        &root.path().join("data"),
        Arc::new(GatedRelease {
            inner: DirectoryRelease::new(release_folder(root.path(), &log)),
            gate: Arc::clone(&gate),
        }),
    );
    let page = "https://music.youtube.com/playlist?list=PLfixture&si=discard";
    resolver.start_when_ready(page.to_owned(), None, 42);
    assert!(resolver.is_resolving());
    assert!(resolver.poll().is_none());
    assert!(resolver.take_playlist().is_none());
    assert!(!log.exists());

    open_gate(&gate);
    let deadline = Instant::now() + Duration::from_secs(20);
    let playlist = loop {
        assert!(resolver.poll().is_none(), "page is not a playable stream");
        if let Some(playlist) = resolver.take_playlist() {
            break playlist.unwrap();
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(playlist.entries[0].title.as_deref(), Some("First"));
    let calls = fs::read_to_string(&log).unwrap();
    assert!(calls.contains("--flat-playlist"));
    assert!(!calls.contains("si=discard"));
    let video = playlist.entries[0].url.clone();
    resolver.start_when_ready(video.clone(), None, 42);
    let done = settle(&mut resolver, Duration::from_secs(10)).unwrap();
    assert_eq!(done.original_url, video);
    assert!(done.outcome.is_ok());
}

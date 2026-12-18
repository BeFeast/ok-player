//! YouTube's bot wall (#1117) driven the way a shell with a player-owned web view
//! drives it: the resolver asks for a PO token, then for the sign-in cookies, and
//! resumes the chain with each answer. A fake `yt-dlp` plays YouTube: it refuses
//! every run except one with an accepted token or a signed-in cookies file.
#![cfg(unix)]

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use okp_core::managed_tools::{Packaging, ReleaseSource, ToolSpec};
use okp_core::playback_failure::PlaybackFailureKind;
use okp_core::url_resolver::{self, UrlResolveError, UrlResolverMode};
use okp_core::youtube_access::{
    AccessStep, ExternalCookies, MAX_PO_TOKEN_LIFETIME, SessionPoToken, SignInOffer, WebCookie,
};
use okp_session::url_resolve::{ResolveCompletion, SessionUrlResolver};
use okp_session::youtube_access::{YoutubeAccessAction, YoutubeAccessEvent};
use okp_test_fixtures::unique_temp_dir;

const VIDEO_ID: &str = "yAOEZbQL2H0";
const URL: &str = "https://youtu.be/yAOEZbQL2H0";

const SCRIPT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls.log"
ok() {
  printf '{"title":"Recovered","duration":5,"url":"http://127.0.0.1:9/v.mp4"}\n'
  exit 0
}
cookies=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--cookies" ]; then cookies="$arg"; fi
  prev="$arg"
done
if [ -n "$cookies" ]; then
  cp "$cookies" "$dir/seen-cookies.txt"
  printf '.youtube.com\tTRUE\t/\tTRUE\t1999999999\t__Secure-1PSIDTS\trotated\n' >> "$cookies"
  if grep -q 'SAPISID' "$cookies"; then ok; fi
fi
case "$*" in
  *"--cookies-from-browser firefox"*) ok ;;
  *"mweb.gvs+GOOD"*) ok ;;
esac
printf "ERROR: [youtube] yAOEZbQL2H0: Sign in to confirm you\342\200\231re not a bot. Use --cookies-from-browser or --cookies for the authentication.\n" >&2
exit 1
"#;

struct Rig {
    _root: tempfile::TempDir,
    dir: PathBuf,
    resolver: SessionUrlResolver,
}

impl Rig {
    fn new(web_view: bool) -> Self {
        let root = unique_temp_dir("okp-youtube-access");
        let dir = if web_view {
            root.path().join("tools/yt-dlp")
        } else {
            root.path().to_path_buf()
        };
        fs::create_dir_all(&dir).unwrap();
        let executable = dir.join("yt-dlp");
        fs::write(&executable, SCRIPT).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_cookie_dir(dir.join("cookies"));
        if web_view {
            struct Offline;
            impl ReleaseSource for Offline {
                fn fetch(&self, _: &str, _: &str, _: u64) -> io::Result<Vec<u8>> {
                    Err(io::Error::other("offline"))
                }
            }
            resolver.set_release_source(Arc::new(Offline));
            resolver.set_data_dir(Some(root.path().to_owned()));
            resolver.configure_access(true, true);
            resolver.wait_for_managed_update();
        } else {
            resolver
                .configure(
                    UrlResolverMode::Executable,
                    Some(executable.to_string_lossy().into_owned()),
                    Some(5_000),
                )
                .unwrap();
            resolver.configure_access(false, false);
        }
        Self {
            _root: root,
            dir,
            resolver,
        }
    }

    fn start(&mut self) {
        let executable = self.resolver.discover().expect("fake yt-dlp");
        self.resolver.start(executable, URL.to_owned(), None, 7);
    }

    /// Poll like the session's event loop until the resolver finishes or asks
    /// the shell for something.
    fn settle(&mut self) -> (Option<ResolveCompletion>, Vec<YoutubeAccessEvent>) {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut events = Vec::new();
        loop {
            let done = self.resolver.poll();
            events.extend(self.resolver.take_access_events());
            let waiting_on_shell = events.iter().any(|event| {
                matches!(
                    event,
                    YoutubeAccessEvent::MintPoToken { .. } | YoutubeAccessEvent::ExportCookies {}
                )
            });
            if done.is_some() || waiting_on_shell || Instant::now() > deadline {
                return (done, events);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn act(&mut self, action: YoutubeAccessAction) {
        self.resolver
            .access_action(&action)
            .expect("action applies");
    }
}

fn po_token(content: &str, lifetime_seconds: u64) -> YoutubeAccessAction {
    YoutubeAccessAction::PoToken {
        video_id: VIDEO_ID.to_owned(),
        visitor_data: Some("CgtWaXNpdG9y".to_owned()),
        content_token: content.to_owned(),
        session_token: None,
        lifetime_seconds,
    }
}

fn account_cookie(name: &str) -> WebCookie {
    WebCookie {
        name: name.to_owned(),
        value: "v".to_owned(),
        domain: ".youtube.com".to_owned(),
        path: "/".to_owned(),
        secure: true,
        http_only: true,
        expires: Some(1_900_000_000),
    }
}

fn bot_wall(completion: Option<ResolveCompletion>) -> (Vec<AccessStep>, SignInOffer) {
    match completion.map(|done| done.outcome) {
        Some(Err(UrlResolveError::BotWall { tried, sign_in, .. })) => (tried, sign_in),
        other => panic!(
            "expected the bot wall, got {:?}",
            other.map(|o| o.map(|s| s.title))
        ),
    }
}

#[test]
fn the_chain_asks_for_a_token_then_the_sign_in_and_offers_sign_in_last() {
    let mut rig = Rig::new(true);
    rig.start();

    let (done, events) = rig.settle();
    assert!(done.is_none(), "the resolver waits for the shell");
    assert_eq!(
        events,
        [YoutubeAccessEvent::MintPoToken {
            video_id: VIDEO_ID.to_owned()
        }]
    );
    assert!(rig.resolver.is_resolving());
    assert_eq!(rig.calls().len(), 2, "default, then alternative clients");

    rig.act(po_token("REFUSED", 600));
    let (done, events) = rig.settle();
    assert!(done.is_none());
    assert_eq!(events, [YoutubeAccessEvent::ExportCookies {}]);
    assert_eq!(
        rig.resolver.cached_po_tokens(),
        0,
        "a refused token is dropped"
    );

    // Not signed in: the shell answers with no cookies.
    rig.act(YoutubeAccessAction::Cookies {
        cookies: Vec::new(),
    });
    let (tried, sign_in) = bot_wall(rig.settle().0);
    assert_eq!(
        tried,
        [
            AccessStep::Default,
            AccessStep::AlternativeClients,
            AccessStep::PoToken
        ]
    );
    assert_eq!(sign_in, SignInOffer::Offered);
    let card = url_resolver::diagnose_resolve_error(&UrlResolveError::BotWall {
        detail: String::new(),
        tried,
        sign_in,
    });
    assert_eq!(card.kind, PlaybackFailureKind::SignInRequired);
    assert!(!rig.resolver.is_resolving());
}

#[test]
fn a_slow_guest_token_lets_the_open_try_saved_sign_in_then_is_cached() {
    let mut rig = Rig::new(true);
    rig.start();
    assert!(matches!(
        rig.settle().1.as_slice(),
        [YoutubeAccessEvent::MintPoToken { .. }]
    ));

    let started = Instant::now();
    loop {
        assert!(rig.resolver.poll().is_none());
        let events = rig.resolver.take_access_events();
        if events == [YoutubeAccessEvent::ExportCookies {}] {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "still waiting on the guest token"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    eprintln!("guest token wait ended at {:?}", started.elapsed());

    rig.act(po_token("GOOD", 600));
    assert_eq!(rig.resolver.cached_po_tokens(), 1);
    rig.act(YoutubeAccessAction::Cookies {
        cookies: vec![account_cookie("SAPISID")],
    });
    assert!(rig.settle().0.unwrap().outcome.is_ok());
    assert!(rig.calls().last().unwrap().contains("--cookies"));
}

#[test]
fn a_minted_token_plays_and_is_reused_for_the_same_video_until_it_expires() {
    let mut rig = Rig::new(true);
    rig.start();
    assert!(matches!(
        rig.settle().1.as_slice(),
        [YoutubeAccessEvent::MintPoToken { .. }]
    ));
    rig.act(po_token("GOOD", 600));
    let done = rig.settle().0.expect("the token plays it");
    assert_eq!(
        done.outcome.expect("stream").title.as_deref(),
        Some("Recovered")
    );
    assert_eq!(done.request_id, 7);
    assert_eq!(rig.resolver.cached_po_tokens(), 1);

    // The next open of the same video carries the cached token on its first walk.
    rig.start();
    let (done, events) = rig.settle();
    assert!(done.expect("plays").outcome.is_ok());
    assert!(events.is_empty(), "no new token is minted: {events:?}");
    let calls = rig.calls();
    assert!(calls.last().unwrap().contains("mweb.gvs+GOOD"), "{calls:?}");

    // A token with no lifetime is not kept.
    let mut fresh = Rig::new(true);
    fresh.start();
    fresh.settle();
    fresh.act(po_token("GOOD", 0));
    assert!(fresh.settle().0.expect("plays").outcome.is_ok());
    assert_eq!(fresh.resolver.cached_po_tokens(), 0);
}

#[test]
fn the_sign_in_cookies_play_it_and_rotated_cookies_go_back_to_the_shell() {
    let mut rig = Rig::new(true);
    rig.start();
    rig.settle();
    rig.act(YoutubeAccessAction::PoTokenUnavailable {
        video_id: VIDEO_ID.to_owned(),
    });
    assert_eq!(rig.settle().1, [YoutubeAccessEvent::ExportCookies {}]);
    let mut foreign = account_cookie("tracker");
    foreign.domain = ".example.com".to_owned();
    rig.act(YoutubeAccessAction::Cookies {
        cookies: vec![account_cookie("SAPISID"), foreign],
    });
    let (done, events) = rig.settle();
    assert!(done.expect("signed in plays it").outcome.is_ok());
    assert!(
        !rig.resolver.retry_after_engine_refusal(URL),
        "no guest retry for legacy recovery"
    );
    let seen = fs::read_to_string(rig.dir.join("seen-cookies.txt")).unwrap();
    assert!(
        seen.contains("SAPISID") && !seen.contains("example.com"),
        "{seen}"
    );
    assert_eq!(
        events,
        [YoutubeAccessEvent::CookiesRotated {
            cookies: vec![WebCookie {
                value: "rotated".to_owned(),
                http_only: false,
                expires: Some(1_999_999_999),
                ..account_cookie("__Secure-1PSIDTS")
            }]
        }]
    );
    let left = fs::read_dir(rig.dir.join("cookies")).unwrap().count();
    assert_eq!(left, 0, "the cookies file is deleted after the resolve");
}

#[test]
fn a_private_session_never_asks_for_or_uses_the_sign_in() {
    let mut rig = Rig::new(true);
    rig.resolver.set_private(true);
    rig.start();
    rig.settle();
    rig.act(YoutubeAccessAction::PoTokenUnavailable {
        video_id: VIDEO_ID.to_owned(),
    });
    let (done, events) = rig.settle();
    assert!(events.is_empty(), "no cookie export in private: {events:?}");
    assert_eq!(bot_wall(done).1, SignInOffer::PrivateSession);

    // Private turned on while the cookies were being exported: they are refused.
    let mut late = Rig::new(true);
    late.start();
    late.settle();
    late.act(YoutubeAccessAction::PoTokenUnavailable {
        video_id: VIDEO_ID.to_owned(),
    });
    assert_eq!(late.settle().1, [YoutubeAccessEvent::ExportCookies {}]);
    late.resolver.set_private(true);
    late.act(YoutubeAccessAction::Cookies {
        cookies: vec![account_cookie("SAPISID")],
    });
    assert_eq!(bot_wall(late.settle().0).1, SignInOffer::PrivateSession);
    assert!(
        !late.dir.join("seen-cookies.txt").exists(),
        "yt-dlp never saw them"
    );
}

#[test]
fn a_shell_without_a_web_view_gets_the_bot_wall_after_the_alternative_clients() {
    let mut rig = Rig::new(false);
    rig.start();
    let (done, events) = rig.settle();
    assert!(events.is_empty());
    let (tried, sign_in) = bot_wall(done);
    assert_eq!(tried, [AccessStep::Default, AccessStep::AlternativeClients]);
    assert_eq!(sign_in, SignInOffer::Unavailable);
}

/// Releases of both tools: a yt-dlp binary and a Deno zip.
struct FakeRelease {
    yt_dlp: Vec<u8>,
    deno_zip: Vec<u8>,
}

impl ReleaseSource for FakeRelease {
    fn fetch(&self, _base_url: &str, name: &str, _limit: u64) -> io::Result<Vec<u8>> {
        let yt_dlp = ToolSpec::yt_dlp().map_or("none", |spec| spec.asset);
        let deno = ToolSpec::deno().map_or("none", |spec| spec.asset);
        let digest = okp_core::sha256sums::sha256_hex;
        let yt_dlp_asset = self.yt_dlp_asset();
        if name == "SHA2-256SUMS" {
            Ok(format!("{}  {yt_dlp}\n", digest(&yt_dlp_asset)).into_bytes())
        } else if name == yt_dlp {
            Ok(yt_dlp_asset)
        } else if name == format!("{deno}.sha256sum") {
            Ok(format!("{}  {deno}\n", digest(&self.deno_zip)).into_bytes())
        } else if name == deno {
            Ok(self.deno_zip.clone())
        } else {
            Err(io::Error::new(io::ErrorKind::NotFound, name.to_owned()))
        }
    }
}

impl FakeRelease {
    /// The script as this platform's release ships it: on its own, or as the
    /// executable of a directory release (macOS).
    fn yt_dlp_asset(&self) -> Vec<u8> {
        match ToolSpec::yt_dlp().map(|spec| spec.packaging) {
            Some(Packaging::ZipDir { entry }) => {
                use std::io::Write;
                let mut buffer = io::Cursor::new(Vec::new());
                {
                    let mut writer = zip::ZipWriter::new(&mut buffer);
                    writer
                        .start_file(
                            entry,
                            zip::write::SimpleFileOptions::default().unix_permissions(0o755),
                        )
                        .unwrap();
                    writer.write_all(&self.yt_dlp).unwrap();
                    writer.finish().unwrap();
                }
                buffer.into_inner()
            }
            _ => self.yt_dlp.clone(),
        }
    }
}

fn deno_zip(script: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut buffer = io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        writer
            .start_file("deno", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(script).unwrap();
        writer.finish().unwrap();
    }
    buffer.into_inner()
}

#[test]
fn the_managed_tools_are_installed_in_the_background_and_used() {
    if ToolSpec::yt_dlp().is_none() || ToolSpec::deno().is_none() {
        return;
    }
    let root = unique_temp_dir("okp-managed-tools");
    let data_dir = root.path().to_path_buf();
    let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
    resolver
        .configure(UrlResolverMode::System, None, Some(5_000))
        .unwrap();
    resolver.set_data_dir(Some(data_dir.clone()));
    // The managed yt-dlp logs its arguments and refuses, so the run shows them.
    let log = data_dir.join("args.log");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\necho \"ERROR: [youtube] x: Sign in to confirm you're not a bot\" >&2\nexit 1\n",
        log.display()
    );
    resolver.set_release_source(Arc::new(FakeRelease {
        yt_dlp: script.into_bytes(),
        deno_zip: deno_zip(b"#!/bin/sh\nexit 0\n"),
    }));
    resolver.configure_access(false, true);
    resolver.wait_for_managed_update();

    let managed: PathBuf = resolver
        .managed_executable()
        .expect("managed copy on")
        .to_path_buf();
    assert!(managed.starts_with(&data_dir));
    assert_eq!(resolver.discover().as_deref(), Some(managed.as_path()));
    let deno = resolver.managed_js_runtime().expect("deno installed");
    assert!(deno.starts_with(&data_dir));

    // Only the current directory release uses Deno on the first attempt.
    resolver.start(managed, URL.to_owned(), None, 1);
    let deadline = Instant::now() + Duration::from_secs(10);
    while resolver.poll().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let args = fs::read_to_string(&log).unwrap_or_default();
    // The fresh install was run once on its own, before any open.
    assert_eq!(args.lines().next(), Some("--version"), "{args}");
    let runs: Vec<&str> = args
        .lines()
        .filter(|line| line.contains("--dump-single-json"))
        .collect();
    let directory_release = matches!(
        ToolSpec::yt_dlp().unwrap().packaging,
        Packaging::ZipDir { .. }
    );
    assert_eq!(runs.len(), if directory_release { 2 } else { 3 }, "{args}");
    let runtime = format!("--js-runtimes deno:{}", deno.display());
    assert_eq!(runs[0].contains(&runtime), directory_release, "{args}");
    assert!(
        runs[1..].iter().all(|line| line.contains(&runtime)),
        "{args}"
    );
    assert_eq!(
        runs[0].contains("player_client=tv_samsung,tv"),
        directory_release,
        "{args}"
    );
    if !directory_release {
        assert!(!runs[0].contains("--extractor-args"), "{args}");
        assert!(!runs[1].contains("--extractor-args"), "{args}");
    }
    assert!(
        runs.last().unwrap().contains(if directory_release {
            "player_client=visionos,android_vr,web_embedded,ios_producer"
        } else {
            "player_client=tv,android_vr,"
        }),
        "{args}"
    );
}

#[test]
fn linux_settings_recovery_offers_configure_settings_and_recovers_with_cookies_or_po_token() {
    // 1. Without configured cookies/token, Linux GTK (web_view=false, settings_recovery=true)
    //    reports SignInOffer::ConfigureSettings -> PlaybackFailureKind::SignInRequired.
    let mut rig = Rig::new(false);
    rig.resolver.set_settings_recovery(true);
    rig.start();
    let (done, events) = rig.settle();
    assert!(events.is_empty());
    let (tried, sign_in) = bot_wall(done);
    assert_eq!(tried, [AccessStep::Default, AccessStep::AlternativeClients]);
    assert_eq!(sign_in, SignInOffer::ConfigureSettings);
    let card = url_resolver::diagnose_resolve_error(&UrlResolveError::BotWall {
        detail: "Sign in to confirm you're not a bot".to_owned(),
        tried,
        sign_in,
    });
    assert_eq!(card.kind, PlaybackFailureKind::SignInRequired);
    assert!(
        card.message
            .contains("Settings → Integration → Online video"),
        "{card:?}"
    );

    // 2. With opt-in browser cookies, recovery succeeds on AccessStep::SignedIn.
    rig.resolver
        .set_external_cookies(Some(ExternalCookies::Browser("firefox".to_owned())));
    rig.start();
    let (done, _) = rig.settle();
    let stream = done
        .expect("completion")
        .outcome
        .expect("browser cookies recover");
    assert_eq!(stream.title.as_deref(), Some("Recovered"));

    // 3. With a session PO token (in memory only), recovery succeeds on AccessStep::PoToken.
    let mut po_rig = Rig::new(false);
    po_rig.resolver.set_settings_recovery(true);
    assert!(po_rig.resolver.set_session_po_token(
        Some(SessionPoToken {
            content_token: "GOOD".to_owned(),
            visitor_data: Some("CgtWaXNpdG9y".to_owned()),
        }),
        MAX_PO_TOKEN_LIFETIME,
    ));
    po_rig.start();
    let (done, _) = po_rig.settle();
    let stream = done
        .expect("completion")
        .outcome
        .expect("session PO token recovers");
    assert_eq!(stream.title.as_deref(), Some("Recovered"));

    // 4. With a Netscape cookies file, recovery succeeds and never mutates the file.
    let mut file_rig = Rig::new(false);
    file_rig.resolver.set_settings_recovery(true);
    let cookies_path = file_rig.dir.join("exported-cookies.txt");
    fs::write(
        &cookies_path,
        "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tsecret\n",
    )
    .unwrap();
    file_rig
        .resolver
        .set_external_cookies(Some(ExternalCookies::File(cookies_path)));
    file_rig.start();
    let (done, _) = file_rig.settle();
    let stream = done
        .expect("completion")
        .outcome
        .expect("cookies file recovers");
    assert_eq!(stream.title.as_deref(), Some("Recovered"));

    // 5. Configured cookies that YouTube still refuses report AlreadySignedIn.
    let mut refused_rig = Rig::new(false);
    refused_rig.resolver.set_settings_recovery(true);
    refused_rig
        .resolver
        .set_external_cookies(Some(ExternalCookies::Browser("chrome".to_owned())));
    refused_rig.start();
    let (done, _) = refused_rig.settle();
    let (tried, sign_in) = bot_wall(done);
    assert!(tried.contains(&AccessStep::SignedIn), "{tried:?}");
    assert_eq!(sign_in, SignInOffer::AlreadySignedIn);
}

#[test]
fn private_session_ignores_external_cookies_and_session_po_token() {
    let mut rig = Rig::new(false);
    rig.resolver.set_settings_recovery(true);
    rig.resolver
        .set_external_cookies(Some(ExternalCookies::Browser("firefox".to_owned())));
    assert!(rig.resolver.set_session_po_token(
        Some(SessionPoToken {
            content_token: "GOOD".to_owned(),
            visitor_data: None,
        }),
        MAX_PO_TOKEN_LIFETIME,
    ));
    rig.resolver.set_private(true);

    rig.start();
    let (done, events) = rig.settle();
    assert!(events.is_empty());
    let (tried, sign_in) = bot_wall(done);
    assert_eq!(tried, [AccessStep::Default, AccessStep::AlternativeClients]);
    assert_eq!(sign_in, SignInOffer::PrivateSession);
    for call in rig.calls() {
        assert!(!call.contains("--cookies-from-browser"), "{call}");
        assert!(!call.contains("mweb.gvs+GOOD"), "{call}");
    }
}

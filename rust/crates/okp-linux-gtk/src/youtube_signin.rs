//! Dedicated one-click YouTube sign-in helper for Linux.
//!
//! Launches a Chromium-family browser (Helium, Chromium, Chrome, or Brave) with an
//! isolated profile dedicated to OK Player so the user's daily browser never rotates
//! `*PSIDTS` cookies out from under the saved session file. Once sign-in lands on
//! YouTube, account cookies are read over the loopback DevTools port, saved with
//! `0600` permissions, and the sign-in window is closed automatically.

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use okp_core::youtube_access::{
    WebCookie, has_youtube_sign_in, is_account_cookie_domain, netscape_cookie_text,
};
use serde_json::Value;

const SIGN_IN_URL: &str =
    "https://accounts.google.com/ServiceLogin?service=youtube&continue=https://www.youtube.com/";
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);
const POLL_INTERVAL: Duration = Duration::from_millis(600);
const CANDIDATE_BINARIES: [&str; 5] = [
    "chromium",
    "chromium-browser",
    "google-chrome",
    "brave",
    "helium-browser",
];

#[derive(Debug)]
pub(crate) enum SignInResult {
    SignedIn { cookies_path: PathBuf },
    Cancelled,
    Failed(String),
}

pub(crate) fn find_chromium_binary() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    chromium_on_path(&path_var)
}

fn chromium_on_path(path_var: &std::ffi::OsStr) -> Option<PathBuf> {
    for name in CANDIDATE_BINARIES {
        for dir in std::env::split_paths(path_var) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub(crate) fn dedicated_profile_dir() -> PathBuf {
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return data_home.join("ok-player").join("youtube-profile");
    }
    if let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return home
            .join(".local")
            .join("share")
            .join("ok-player")
            .join("youtube-profile");
    }
    PathBuf::from(".local/share/ok-player/youtube-profile")
}

pub(crate) fn managed_cookies_file_path() -> PathBuf {
    if let Some(config_home) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return config_home.join("ok-player").join("youtube-cookies.txt");
    }
    if let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return home
            .join(".config")
            .join("ok-player")
            .join("youtube-cookies.txt");
    }
    PathBuf::from(".config/ok-player/youtube-cookies.txt")
}

pub(crate) fn is_managed_cookies_file(path: &Path) -> bool {
    is_managed_cookies_file_against(path, &managed_cookies_file_path())
}

fn is_managed_cookies_file_against(path: &Path, managed: &Path) -> bool {
    if path == managed {
        return true;
    }
    match (fs::canonicalize(path), fs::canonicalize(managed)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub(crate) fn file_has_live_youtube_sign_in(path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let account: Vec<WebCookie> = okp_core::youtube_access::parse_netscape_cookie_text(&raw)
        .into_iter()
        .filter(|cookie| is_account_cookie_domain(&cookie.domain))
        .collect();
    has_youtube_sign_in(&account, unix_now())
}

/// Parse a CDP `Storage.getCookies` JSON response into account-scoped `WebCookie`s.
pub(crate) fn parse_cdp_cookies(value: &Value) -> Vec<WebCookie> {
    let Some(items) = value
        .pointer("/result/cookies")
        .and_then(Value::as_array)
        .or_else(|| value.get("cookies").and_then(Value::as_array))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(val) = item.get("value").and_then(Value::as_str) else {
            continue;
        };
        let Some(domain) = item.get("domain").and_then(Value::as_str) else {
            continue;
        };
        if name.is_empty() || !is_account_cookie_domain(domain) {
            continue;
        }
        let path = item.get("path").and_then(Value::as_str).unwrap_or("/");
        let secure = item.get("secure").and_then(Value::as_bool).unwrap_or(false);
        let http_only = item
            .get("httpOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let expires = item
            .get("expires")
            .and_then(Value::as_f64)
            .filter(|exp| exp.is_finite() && *exp > 0.0)
            .map(|exp| exp.floor() as i64);
        out.push(WebCookie {
            name: name.to_owned(),
            value: val.to_owned(),
            domain: domain.to_owned(),
            path: path.to_owned(),
            secure,
            http_only,
            expires,
        });
    }
    out
}

pub(crate) fn start_youtube_sign_in() -> mpsc::Receiver<SignInResult> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("okp-youtube-signin".to_owned())
        .spawn(move || {
            let result = run_sign_in_flow();
            let _ = tx.send(result);
        })
        .ok();
    rx
}

fn run_sign_in_flow() -> SignInResult {
    let Some(binary) = find_chromium_binary() else {
        return SignInResult::Failed(
            "No Chromium-compatible browser found (install Helium, Chromium, Chrome, or Brave)."
                .to_owned(),
        );
    };
    let profile_dir = dedicated_profile_dir();
    if let Err(err) = fs::create_dir_all(&profile_dir) {
        return SignInResult::Failed(format!("Could not create sign-in profile directory: {err}"));
    }
    prepare_profile_dir(&profile_dir);
    let cookies_path = managed_cookies_file_path();
    let port = match pick_free_loopback_port() {
        Ok(port) => port,
        Err(err) => return SignInResult::Failed(format!("Could not reserve local port: {err}")),
    };

    let mut child = match spawn_sign_in_browser(&binary, &profile_dir, port) {
        Ok(child) => child,
        Err(err) => return SignInResult::Failed(format!("Could not launch browser: {err}")),
    };

    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(2)))
            .timeout_connect(Some(Duration::from_secs(1)))
            .http_status_as_error(false)
            .build(),
    );
    let targets_url = format!("http://127.0.0.1:{port}/json");
    let deadline = Instant::now() + SIGN_IN_TIMEOUT;

    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return SignInResult::Cancelled;
        }
        if let Some(ws_url) = find_youtube_page_ws(&agent, &targets_url)
            && let Some(cookies) = fetch_cdp_cookies(&ws_url)
            && has_youtube_sign_in(&cookies, unix_now())
        {
            // Give YouTube's initial document response a moment to finish setting
            // rotated session cookies (such as __Secure-1PSIDTS / LOGIN_INFO).
            thread::sleep(Duration::from_secs(2));
            let final_cookies = fetch_cdp_cookies(&ws_url)
                .filter(|refetched| has_youtube_sign_in(refetched, unix_now()))
                .unwrap_or(cookies);
            let write_result = write_cookies_file_atomic(&cookies_path, &final_cookies);
            graceful_close_browser(&ws_url, &mut child);
            return match write_result {
                Ok(()) => SignInResult::SignedIn { cookies_path },
                Err(err) => SignInResult::Failed(format!("Could not save cookies file: {err}")),
            };
        }
        thread::sleep(POLL_INTERVAL);
    }

    stop_child(&mut child);
    SignInResult::Failed("YouTube sign-in timed out before completing login.".to_owned())
}

fn pick_free_loopback_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

fn prepare_profile_dir(profile_dir: &Path) {
    // Chromium owns its Singleton files and detects stale locks on startup.
    let sentinel = profile_dir.join("First Run");
    if !sentinel.exists() {
        let _ = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(sentinel);
    }
}

pub(crate) fn clear_dedicated_profile() {
    let dir = dedicated_profile_dir();
    if dir.ends_with("ok-player/youtube-profile") && dir.exists() {
        let _ = fs::remove_dir_all(dir);
    }
}

fn build_sign_in_args(profile_dir: &Path, port: u16) -> Vec<String> {
    vec![
        format!("--user-data-dir={}", profile_dir.display()),
        "--remote-debugging-address=127.0.0.1".to_owned(),
        format!("--remote-debugging-port={port}"),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--disable-extensions".to_owned(),
        "--disable-sync".to_owned(),
        "--new-window".to_owned(),
        "--window-size=560,760".to_owned(),
        SIGN_IN_URL.to_owned(),
    ]
}

fn spawn_sign_in_browser(binary: &Path, profile_dir: &Path, port: u16) -> std::io::Result<Child> {
    Command::new(binary)
        .args(build_sign_in_args(profile_dir, port))
        .env_remove("HELIUM_USER_FLAGS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn find_youtube_page_ws(agent: &ureq::Agent, targets_url: &str) -> Option<String> {
    let resp = agent.get(targets_url).call().ok()?;
    if !(200..300).contains(&resp.status().as_u16()) {
        return None;
    }
    let body = resp.into_body().read_to_string().ok()?;
    let targets: Value = serde_json::from_str(&body).ok()?;
    let arr = targets.as_array()?;
    for target in arr {
        let kind = target.get("type").and_then(Value::as_str).unwrap_or("");
        if kind != "page" {
            continue;
        }
        let url = target.get("url").and_then(Value::as_str).unwrap_or("");
        if url.starts_with("https://www.youtube.com") || url.starts_with("https://m.youtube.com") {
            return target
                .get("webSocketDebuggerUrl")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
    }
    None
}

fn fetch_cdp_cookies(ws_url: &str) -> Option<Vec<WebCookie>> {
    let (mut socket, _) = tungstenite::connect(ws_url).ok()?;
    let command = r#"{"id":1,"method":"Storage.getCookies"}"#;
    socket
        .send(tungstenite::Message::Text(command.into()))
        .ok()?;
    for _ in 0..16 {
        let msg = socket.read().ok()?;
        let tungstenite::Message::Text(text) = msg else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
            continue;
        };
        if value.get("id").and_then(Value::as_u64) == Some(1) {
            let _ = socket.close(None);
            return Some(parse_cdp_cookies(&value));
        }
    }
    let _ = socket.close(None);
    None
}

fn write_cookies_file_atomic(path: &Path, cookies: &[WebCookie]) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cookies path has no parent",
        )
    })?;
    fs::create_dir_all(parent)?;
    let text = netscape_cookie_text(cookies);
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(text.as_bytes())?;
    tmp.persist(path).map_err(|err| err.error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn graceful_close_browser(ws_url: &str, child: &mut Child) {
    if let Ok((mut socket, _)) = tungstenite::connect(ws_url) {
        let _ = socket.send(tungstenite::Message::Text(
            r#"{"id":2,"method":"Browser.close"}"#.into(),
        ));
        let _ = socket.close(None);
    }
    let deadline = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    stop_child(child);
}

fn stop_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chromium_precedes_helium_when_both_are_installed() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let path = std::env::join_paths([first.path(), second.path()]).unwrap();
        let helium = first.path().join("helium-browser");
        let chromium = second.path().join("chromium");
        fs::write(&helium, []).unwrap();
        assert_eq!(chromium_on_path(&path), Some(helium));
        fs::write(&chromium, []).unwrap();
        assert_eq!(chromium_on_path(&path), Some(chromium));
    }

    #[test]
    fn preparing_a_profile_preserves_browser_owned_locks() {
        let profile = tempfile::tempdir().unwrap();
        let lock = profile.path().join("SingletonLock");
        fs::write(&lock, b"held").unwrap();
        prepare_profile_dir(profile.path());
        assert_eq!(fs::read(lock).unwrap(), b"held");
    }

    #[test]
    fn parse_cdp_cookies_keeps_account_cookies_and_preserves_expiry_and_flags() {
        let payload = json!({
            "id": 1,
            "result": {
                "cookies": [
                    {
                        "name": "SAPISID",
                        "value": "abc123",
                        "domain": ".youtube.com",
                        "path": "/",
                        "secure": true,
                        "httpOnly": false,
                        "expires": 1_893_456_000.75
                    },
                    {
                        "name": "__Secure-1PSIDTS",
                        "value": "session-ts",
                        "domain": ".google.com",
                        "path": "/",
                        "secure": true,
                        "httpOnly": true,
                        "expires": -1
                    },
                    {
                        "name": "TRACK",
                        "value": "drop-me",
                        "domain": ".example.org",
                        "path": "/",
                        "secure": true,
                        "httpOnly": false,
                        "expires": 1_893_456_000
                    }
                ]
            }
        });
        let parsed = parse_cdp_cookies(&payload);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "SAPISID");
        assert_eq!(parsed[0].domain, ".youtube.com");
        assert!(parsed[0].secure);
        assert!(!parsed[0].http_only);
        assert_eq!(parsed[0].expires, Some(1_893_456_000));
        assert_eq!(parsed[1].name, "__Secure-1PSIDTS");
        assert_eq!(parsed[1].domain, ".google.com");
        assert!(parsed[1].http_only);
        assert_eq!(parsed[1].expires, None);
        assert!(has_youtube_sign_in(&parsed, 1_800_000_000));
    }

    #[test]
    fn sign_in_args_use_clean_window_without_app_mode_or_extensions() {
        let args = build_sign_in_args(Path::new("/tmp/yt-profile"), 41234);
        assert!(args.iter().any(|a| a == "--new-window"), "{args:?}");
        assert!(args.iter().any(|a| a == "--disable-extensions"), "{args:?}");
        assert!(args.iter().any(|a| a == "--disable-sync"), "{args:?}");
        assert!(args.iter().any(|a| a == "--no-first-run"), "{args:?}");
        assert!(
            args.iter().all(|a| !a.starts_with("--app=")),
            "must not use --app=: {args:?}"
        );
        assert_eq!(args.last().map(String::as_str), Some(SIGN_IN_URL));
    }

    #[test]
    fn managed_cookies_file_predicate_distinguishes_external_files() {
        let dir = tempfile::tempdir().unwrap();
        let managed = dir.path().join("youtube-cookies.txt");
        let external = dir.path().join("browser-export-cookies.txt");
        fs::write(&managed, "# Netscape HTTP Cookie File\n").unwrap();
        fs::write(&external, "# Netscape HTTP Cookie File\n").unwrap();

        assert!(is_managed_cookies_file_against(&managed, &managed));
        assert!(!is_managed_cookies_file_against(&external, &managed));
    }
}

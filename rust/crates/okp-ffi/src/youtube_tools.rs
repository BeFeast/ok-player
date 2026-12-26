//! The player's own yt-dlp and Deno ([`okp_core::managed_tools`]) for a shell that
//! runs yt-dlp itself and bundles both programs: the Windows shell (#1519). The core
//! decides when to look for a release, what to download and what counts as intact.
//! A copy that is missing or fails to update leaves the bundled one in use.

use okp_core::managed_tools::{
    BOT_WALL_RECHECK, CHECK_INTERVAL, ManagedTool, ManagedToolsSetting, ReleaseSource, ToolSpec,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    data_dir: PathBuf,
    /// Look for a release now, if a check is due.
    #[serde(default)]
    check: bool,
    /// YouTube has just refused a lookup, so a check is due sooner.
    #[serde(default)]
    refused: bool,
    /// A folder with release files instead of the official releases, for tests.
    #[serde(default)]
    source: Option<PathBuf>,
}

#[derive(Default, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Reply {
    yt_dlp: Option<PathBuf>,
    deno: Option<PathBuf>,
    updating: bool,
}

type Source = Arc<dyn ReleaseSource + Send + Sync>;

/// The data directories with a check under way.
fn updating() -> MutexGuard<'static, HashSet<PathBuf>> {
    static UPDATING: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);
    UPDATING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Ends the check of a data directory, also when its thread panics.
struct Updating(PathBuf);

impl Drop for Updating {
    fn drop(&mut self) {
        updating().remove(&self.0);
    }
}

/// Look for releases of the `tools` that are due, on a thread of its own.
fn check(data_dir: &Path, tools: &[ManagedTool], source: Source, refused: bool, now: u64) {
    let interval = if refused {
        BOT_WALL_RECHECK
    } else {
        CHECK_INTERVAL
    };
    let due: Vec<ManagedTool> = tools
        .iter()
        .filter(|tool| tool.check_due_beside_bundled(now, interval))
        .cloned()
        .collect();
    if due.is_empty() || !updating().insert(data_dir.to_owned()) {
        return;
    }
    let ends = Updating(data_dir.to_owned());
    // A thread that cannot start drops `ends` with the closure.
    let _ = thread::Builder::new()
        .name("okp-youtube-tools".into())
        .spawn(move || {
            let _ends = ends;
            for tool in due {
                // Offline, a full disk, a wrong checksum: what is there stays in
                // use and a later check tries again.
                let _ = tool.update(source.as_ref(), now);
            }
        });
}

fn perform(request: &Request, tools: &[ManagedTool], setting: &ManagedToolsSetting) -> Reply {
    let Some(source) = setting.release_source() else {
        return Reply::default();
    };
    if request.check {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        check(&request.data_dir, tools, source, request.refused, now);
    }
    let installed = |name: &str| {
        let tool = tools.iter().find(|tool| tool.spec().name == name)?;
        tool.installed()
    };
    reply(&request.data_dir, installed)
}

/// Whether a check is under way is asked before the files are. In the other order
/// a check that ends in between gives "no copy, and nothing is being installed"
/// while the new copy is there.
fn reply(data_dir: &Path, installed: impl Fn(&str) -> Option<PathBuf>) -> Reply {
    let updating = updating().contains(data_dir);
    Reply {
        yt_dlp: installed("yt-dlp"),
        deno: installed("deno"),
        updating,
    }
}

/// Where the player's own yt-dlp and Deno are, and a check for newer releases.
/// `request` is a JSON object: `dataDir`, the absolute folder that holds `tools`;
/// `check` to look for a release on another thread if one is due; `refused` when
/// YouTube has just refused a lookup, which makes it due sooner; `source`, a folder
/// with release files for tests. This never waits for the network.
///
/// The reply is `{"ytDlp", "deno", "updating"}`. A path is null while there is no
/// copy, or when `OKP_MANAGED_TOOLS=off`: use the bundled program then. The requests
/// to the release server carry nothing about what is played. Null for a request
/// that is not valid. Release the reply with `okp_string_free`.
///
/// # Safety
/// `request` must be null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_youtube_tools_request(request: *const c_char) -> *mut c_char {
    if request.is_null() {
        return ptr::null_mut();
    }
    let request = unsafe { CStr::from_ptr(request) }.to_bytes();
    let Ok(request) = serde_json::from_slice::<Request>(request) else {
        return ptr::null_mut();
    };
    if !request.data_dir.is_absolute() {
        return ptr::null_mut();
    }
    let tools: Vec<ManagedTool> = [ToolSpec::yt_dlp(), ToolSpec::deno()]
        .into_iter()
        .flatten()
        .map(|spec| ManagedTool::new(&request.data_dir, spec))
        .collect();
    let setting = match (ManagedToolsSetting::from_env(), &request.source) {
        (ManagedToolsSetting::Off, _) => ManagedToolsSetting::Off,
        (_, Some(folder)) => ManagedToolsSetting::Directory(folder.clone()),
        (setting, None) => setting,
    };
    serde_json::to_vec(&perform(&request, &tools, &setting))
        .ok()
        .and_then(|reply| CString::new(reply).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_core::managed_tools::{Checksums, Packaging};
    use okp_core::sha256sums::sha256_hex;
    use serde_json::{Value, json};
    use std::cell::Cell;
    use std::fs;
    use std::time::{Duration, Instant};

    /// Only a step that never happens uses this up.
    const LIMIT: Duration = Duration::from_secs(40);

    /// Plain files, so that this runs the same on every host.
    fn tools(data_dir: &Path) -> Vec<ManagedTool> {
        ["yt-dlp", "deno"]
            .map(|name| {
                let spec = ToolSpec {
                    name,
                    base_url: "https://releases.invalid",
                    asset: name,
                    checksums: Checksums::PerAsset,
                    packaging: Packaging::Binary,
                };
                ManagedTool::new(data_dir, spec)
            })
            .into()
    }

    fn publish(folder: &Path, name: &str, program: &[u8]) {
        fs::write(folder.join(name), program).unwrap();
        fs::write(
            folder.join(format!("{name}.sha256sum")),
            sha256_hex(program),
        )
        .unwrap();
    }

    fn ask(data_dir: &Path, release: &Path, check: bool, refused: bool) -> Reply {
        let request = Request {
            data_dir: data_dir.to_owned(),
            check,
            refused,
            source: None,
        };
        let setting = ManagedToolsSetting::Directory(release.to_owned());
        perform(&request, &tools(data_dir), &setting)
    }

    fn settled(data_dir: &Path, release: &Path) -> Reply {
        let deadline = Instant::now() + LIMIT;
        loop {
            let reply = ask(data_dir, release, false, false);
            if !reply.updating {
                return reply;
            }
            assert!(Instant::now() < deadline, "the check never ended");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Set when the player last looked, `ago` seconds before now.
    fn checked(data_dir: &Path, ago: u64) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        for name in ["yt-dlp", "deno"] {
            let file = data_dir.join("tools").join(name).join("state.json");
            let mut state: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            state["checked_at"] = json!(now.as_secs() - ago);
            fs::write(&file, state.to_string()).unwrap();
        }
    }

    #[test]
    fn a_check_installs_both_in_the_background_and_one_bad_file_does_not_stop_the_other() {
        let (data, release) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        publish(release.path(), "yt-dlp", b"one");
        publish(release.path(), "deno", b"runtime");
        fs::write(release.path().join("yt-dlp"), b"tampered").unwrap();

        assert_eq!(ask(data.path(), release.path(), false, false).yt_dlp, None);
        assert!(!data.path().join("tools").exists(), "nobody asked to look");
        ask(data.path(), release.path(), true, false);
        let reply = settled(data.path(), release.path());
        assert_eq!(reply.yt_dlp, None);
        assert_eq!(fs::read(reply.deno.unwrap()).unwrap(), b"runtime");
    }

    #[test]
    fn a_check_that_ends_while_the_copies_are_looked_up_is_still_under_way_in_the_reply() {
        let data = tempfile::tempdir().unwrap();
        assert!(updating().insert(data.path().to_owned()));
        let ends = Cell::new(Some(Updating(data.path().to_owned())));
        // The look comes just before the copy is there, and the check ends right after it.
        let too_early = |_: &str| {
            drop(ends.take());
            None
        };
        assert!(reply(data.path(), too_early).updating, "ask again");
        assert!(!reply(data.path(), too_early).updating);
    }

    #[test]
    fn a_refusal_makes_a_check_due_after_an_hour_and_otherwise_a_day_passes() {
        let (data, release) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        publish(release.path(), "yt-dlp", b"one");
        publish(release.path(), "deno", b"runtime");
        ask(data.path(), release.path(), true, false);
        settled(data.path(), release.path());

        publish(release.path(), "yt-dlp", b"two");
        let steps: [(u64, bool, &[u8]); 4] = [
            (3_000, true, b"one"),
            (80_000, false, b"one"),
            (4_000, true, b"two"),
            (90_000, false, b"three"),
        ];
        for (ago, refused, expected) in steps {
            if expected == b"three" {
                publish(release.path(), "yt-dlp", expected);
            }
            checked(data.path(), ago);
            ask(data.path(), release.path(), true, refused);
            let installed = settled(data.path(), release.path()).yt_dlp.unwrap();
            assert_eq!(fs::read(installed).unwrap(), expected, "{ago} s, {refused}");
        }
    }

    #[test]
    fn switched_off_it_names_nothing_and_looks_for_nothing() {
        let (data, release) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        publish(release.path(), "yt-dlp", b"one");
        publish(release.path(), "deno", b"runtime");
        ask(data.path(), release.path(), true, false);
        assert!(settled(data.path(), release.path()).yt_dlp.is_some());

        let request = Request {
            data_dir: data.path().to_owned(),
            check: true,
            refused: true,
            source: None,
        };
        let reply = perform(&request, &tools(data.path()), &ManagedToolsSetting::Off);
        assert_eq!(reply, Reply::default());
    }

    #[test]
    fn invalid_requests_are_refused_and_an_empty_folder_has_no_copies() {
        let request = |request: &str| {
            let request = CString::new(request).unwrap();
            let reply = unsafe { okp_youtube_tools_request(request.as_ptr()) };
            (!reply.is_null()).then(|| {
                let bytes = unsafe { CStr::from_ptr(reply) }.to_bytes().to_vec();
                unsafe { crate::okp_string_free(reply) };
                serde_json::from_slice::<Value>(&bytes).unwrap()
            })
        };
        assert!(unsafe { okp_youtube_tools_request(ptr::null()) }.is_null());
        for invalid in ["", "{}", r#"{"dataDir":"tools"}"#, r#"{"dataDir":1}"#] {
            assert_eq!(request(invalid), None, "{invalid}");
        }
        let data = tempfile::tempdir().unwrap();
        assert_eq!(
            request(&json!({ "dataDir": data.path() }).to_string()),
            Some(json!({"ytDlp": null, "deno": null, "updating": false}))
        );
    }
}

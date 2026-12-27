//! A replay cache and a Save Video coordinator over one stand-in `yt-dlp` that logs every
//! run and holds the download until the test lets it go. Nothing asks the network.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use okp_core::page_facts::{self, PageFacts};
use okp_core::youtube_access::ExternalCookies;
use okp_test_fixtures::write_executable;

use super::SharedReplayDownload;
use crate::replay_cache::SessionReplayCache;
use crate::save_video::{
    PrepareInput, SaveVideoActionResult, SaveVideoEvent, SaveVideoPhase, SessionSaveVideo,
};

const SELECTOR: &str = "best";
const ROOMY: u64 = 64 * 1024 * 1024;
/// Only the download of the cache ends this way, not one the Save starts by itself.
const CACHE_FAILS: &str = r#"[[ "$kind" != mkv ]] && exit 1"#;

/// The video a test is about and what its download does.
struct Film {
    name: &'static str,
    /// The container of the page, which the cache keeps.
    kind: &'static str,
    capacity: u64,
    /// What the stand-in does once released, before it writes a file.
    ending: &'static str,
    cookies: bool,
}

impl Film {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            kind: "wav",
            capacity: ROOMY,
            ending: "",
            cookies: false,
        }
    }
}

struct Bench {
    // Dropped first: they stop what still writes to the folder.
    save: SessionSaveVideo,
    cache: SessionReplayCache,
    root: tempfile::TempDir,
    url: String,
    private: bool,
    events: Vec<SaveVideoEvent>,
    notices: Vec<String>,
}

impl Bench {
    /// The replay cache is downloading the video of `name` and waits for [`Self::release`].
    fn downloading(name: &'static str) -> Self {
        Self::of(Film::new(name))
    }

    fn of(film: Film) -> Self {
        let Film {
            name,
            kind,
            capacity,
            ending,
            cookies,
        } = film;
        let root = tempfile::tempdir().unwrap();
        for folder in ["videos", "data"] {
            fs::create_dir(root.path().join(folder)).unwrap();
        }
        let codecs: &[&str] = match kind {
            "mp4" => &["-c:v", "mpeg4", "-c:a", "aac"],
            "webm" => &["-c:v", "libvpx", "-c:a", "libopus"],
            _ => &["-vn", "-c:a", "pcm_s16le"],
        };
        for container in [kind, "mkv"] {
            let made = Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error"])
                .args(["-f", "lavfi", "-i", "testsrc=s=64x36:r=10:d=1"])
                .args(["-f", "lavfi", "-i", "sine=d=1"])
                .args(codecs)
                .arg(root.path().join(format!("film.{container}")))
                .status()
                .expect("these tests need ffmpeg");
            assert!(made.success());
        }
        let tool = root.path().join("yt-dlp");
        write_executable(
            &tool,
            format!(
                r#"#!/usr/bin/env bash
root='{root}'
case " $* " in
  *" --dump-single-json "*)
    echo probe >> "$root/log"
    echo '{{"_type":"video","id":"one","duration":1.0,"acodec":"pcm_s16le","is_live":false}}'
    exit 0 ;;
esac
kind={kind}
stage=''
prev=''
for arg in "$@"; do
  [[ "$prev" == "--paths" ]] && stage="$arg"
  [[ "$prev" == "--remux-video" ]] && kind="$arg"
  prev="$arg"
done
echo $$ >> "$root/pids"
echo "download $kind" >> "$root/log"
while [[ ! -e "$root/released" ]]; do
  printf 'OKP-PROGRESS\t400\t1000\t1000\n'
  sleep 0.02
done
{ending}
cp "$root/film.$kind" "$stage/media.$kind"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.$kind"
printf 'OKP-META\tone\t1.0\tNA\tnone\tpcm_s16le\tNA\tNA\tfalse\tnot_live\tnone\n'
"#,
                root = root.path().display(),
            ),
        );
        let url = format!("https://example.test/shared/{name}");
        // Known to have no chapters, so that no save looks the page up.
        page_facts::remember(
            &url,
            PageFacts {
                chapters_known: true,
                ..PageFacts::default()
            },
        );
        let mut cache = SessionReplayCache::new(
            Some(root.path().join("cache")),
            true,
            capacity,
            Some(tool),
            Arc::new(|| {}),
        );
        if cookies {
            let file = root.path().join("cookies.txt");
            fs::write(&file, "# Netscape HTTP Cookie File\n").unwrap();
            cache.set_youtube_cookies(Some(&ExternalCookies::File(file)));
        }
        cache.offer_stream(url.clone(), 1, Some(SELECTOR.to_owned()));
        let mut bench = Self {
            save: SessionSaveVideo::new(Some(root.path().join("data")), Arc::new(|| {})),
            cache,
            root,
            url,
            private: false,
            events: Vec::new(),
            notices: Vec::new(),
        };
        bench.until("the cache downloads", |bench| bench.runs("download") == 1);
        assert!(bench.cache.is_downloading());
        bench
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.path().join("log")).unwrap_or_default()
    }

    fn runs(&self, what: &str) -> usize {
        self.log().lines().filter(|l| l.starts_with(what)).count()
    }

    /// Whether the first `yt-dlp` that downloaded, the one of the cache, still runs.
    fn first_download_runs(&self) -> bool {
        let pids = fs::read_to_string(self.root.path().join("pids")).unwrap();
        let pid = pids.lines().next().unwrap().parse::<libc::pid_t>().unwrap();
        // SAFETY: signal zero only asks whether the process is there.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// Put a script in the place of ffmpeg. `$out` is the file it is to write.
    fn ffmpeg(&mut self, body: &str) {
        let tool = self.root.path().join("ffmpeg");
        let root = self.root.path().display();
        write_executable(
            &tool,
            format!(
                "#!/usr/bin/env bash\nroot='{root}'\nout=\"${{@: -1}}\"\nout=\"${{out#file:}}\"\n{body}\n"
            ),
        );
        self.save.set_download_tools(Vec::new(), Some(tool));
    }

    fn release(&self) {
        fs::write(self.root.path().join("released"), b"").unwrap();
    }

    fn poll_cache(&mut self) {
        let url = self.url.clone();
        let polled = self.cache.poll(1, Some(&url), Some(1.0), true, false);
        self.notices.extend(polled.notices);
    }

    fn poll_save(&mut self) {
        self.events.extend(self.save.poll(self.private));
    }

    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "{what}: {:?} {:?} {}",
                self.events,
                self.notices,
                self.log()
            );
            self.poll_save();
            self.poll_cache();
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn share(&mut self) -> Option<SharedReplayDownload> {
        let url = self.url.clone();
        self.cache.share_download(&url, Some(SELECTOR))
    }

    fn prepare(&mut self, share: Option<SharedReplayDownload>) -> u64 {
        let input = PrepareInput {
            original_url: self.url.clone(),
            requested_title: Some("Film".to_owned()),
            current_title: None,
            history_title: None,
            format_selector: Some(SELECTOR.to_owned()),
            private_at_start: self.private,
            is_live: false,
            yt_dlp_available: true,
            acquired_replay: None,
        };
        match self.save.prepare_sharing(input, share) {
            SaveVideoActionResult::Prepared {
                job_id,
                original_url,
                suggested_filename,
                from_cache: false,
                ..
            } => {
                // The chooser opens at once with the name any uncached save gets.
                assert_eq!(original_url, self.url);
                assert_eq!(suggested_filename, "Film.mkv");
                job_id
            }
            other => panic!("{other:?}"),
        }
    }

    fn target(&self, extension: &str) -> PathBuf {
        self.root.path().join(format!("videos/Film.{extension}"))
    }

    fn confirm(&mut self, job_id: u64, extension: &str) {
        let target = self.target(extension);
        self.confirm_at(job_id, &target);
    }

    fn confirm_at(&mut self, job_id: u64, target: &Path) {
        let target = target.to_string_lossy().into_owned();
        let tool = self.root.path().join("yt-dlp");
        let (result, events) = self.save.confirm_destination(job_id, target, Some(tool));
        assert_eq!(result, SaveVideoActionResult::Started { job_id });
        self.events.extend(events);
    }

    /// The last question for another destination: what it says and the suffix it wants.
    fn asked_again(&self) -> Option<(&str, &str)> {
        self.events.iter().rev().find_map(|event| match event {
            SaveVideoEvent::ChooseAgain {
                message,
                required_extension,
                ..
            } => Some((message.as_str(), required_extension.as_str())),
            _ => None,
        })
    }

    /// Every file below the folder of the saved videos.
    fn files_beside_the_destination(&self) -> Vec<PathBuf> {
        let mut folders = vec![self.root.path().join("videos")];
        let mut files = Vec::new();
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).into_iter().flatten() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    files.push(path);
                }
            }
        }
        files
    }

    /// A save that joined the running download and has its destination.
    fn save_along(&mut self) -> u64 {
        let share = self.share().expect("a download to join");
        let job_id = self.prepare(Some(share));
        self.confirm(job_id, "mkv");
        job_id
    }

    fn saved(&self) -> Option<bool> {
        self.events.iter().find_map(|event| match event {
            SaveVideoEvent::Saved {
                original_url,
                recorded_mapping,
                ..
            } => {
                assert_eq!(original_url, &self.url);
                Some(*recorded_mapping)
            }
            _ => None,
        })
    }

    fn failure(&self) -> Option<&str> {
        self.events.iter().find_map(|event| match event {
            SaveVideoEvent::Failed { message, .. } => Some(message.as_str()),
            _ => None,
        })
    }

    fn canceled(&self) -> bool {
        self.events
            .iter()
            .any(|event| matches!(event, SaveVideoEvent::Canceled { .. }))
    }

    fn entries(&self) -> u64 {
        self.cache.view(None, 1, false, None).entry_count
    }

    /// The saved file is a Matroska file with the sound of the video, and the save left
    /// nothing beside it.
    fn assert_only_the_film_is_there(&self) {
        let film = self.target("mkv");
        assert!(
            fs::read(&film)
                .unwrap()
                .starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        );
        let sound = |file: PathBuf| {
            let hash = Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error", "-i"])
                .arg(file)
                .args(["-f", "md5", "-"])
                .output()
                .unwrap();
            assert!(hash.status.success(), "{hash:?}");
            hash.stdout
        };
        assert_eq!(sound(film), sound(self.root.path().join("film.wav")));
        assert_eq!(self.names("videos"), ["Film.mkv"]);
    }

    fn names(&self, folder: &str) -> Vec<String> {
        fs::read_dir(self.root.path().join(folder))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }
}

#[test]
fn one_download_serves_the_cache_and_the_save() {
    let mut bench = Bench::downloading("both");
    bench.save_along();
    bench.until("the save shows the progress", |bench| {
        bench.events.iter().any(|event| {
            matches!(
                event,
                SaveVideoEvent::Progress {
                    phase: SaveVideoPhase::Downloading,
                    percent: Some(40),
                    ..
                }
            )
        })
    });
    bench.release();
    // The save asks first and often. It neither takes the cache's events nor its file.
    for _ in 0..40 {
        bench.poll_save();
        thread::sleep(Duration::from_millis(5));
    }
    bench.until("both have the video", |bench| {
        bench.saved().is_some() && bench.entries() == 1
    });

    assert_eq!(bench.saved(), Some(true));
    assert_eq!(bench.notices, ["Replay ready for History"]);
    assert_eq!((bench.runs("probe"), bench.runs("download")), (1, 1));
    bench.assert_only_the_film_is_there();

    // What the viewer saved is not the cache's to evict or to clear.
    assert_eq!(bench.cache.view(None, 1, false, None).pinned_count, 0);
    bench.cache.clear_all().unwrap();
    assert_eq!(bench.entries(), 0);
    bench.assert_only_the_film_is_there();
    let index = fs::read_to_string(bench.root.path().join("data/saved-videos.json")).unwrap();
    assert!(index.contains(&bench.url) && !index.contains("replay-cache"));
}

#[test]
fn cancelling_the_save_leaves_the_cache_its_download() {
    let mut bench = Bench::downloading("save-leaves");
    let job_id = bench.save_along();
    let (_, events) = bench.save.cancel(Some(job_id));
    bench.events.extend(events);
    bench.until("the save is canceled", Bench::canceled);
    assert!(bench.cache.is_downloading());

    bench.release();
    bench.until("the cache has it", |bench| bench.entries() == 1);
    assert_eq!(bench.runs("download"), 1);
    assert_eq!(bench.notices, ["Replay ready for History"]);
    assert!(bench.saved().is_none() && bench.names("videos").is_empty());
}

#[test]
fn a_dismissed_chooser_gives_the_place_up() {
    let mut bench = Bench::downloading("dismissed");
    let share = bench.share();
    let job_id = bench.prepare(share);
    assert!(bench.share().is_none(), "one save has the place");
    bench.save.dismiss_picker(job_id, None);
    assert!(bench.share().is_some());
    assert!(bench.first_download_runs());
}

#[test]
fn the_download_makes_way_for_playback_until_the_destination_is_confirmed() {
    let mut bench = Bench::downloading("makes-way");
    let share = bench.share();
    let job_id = bench.prepare(share);
    assert!(bench.cache.yield_to_playback(), "only the chooser is open");
    bench.confirm(job_id, "mkv");
    bench.until("the save downloads by itself", |bench| {
        bench.runs("download mkv") == 1
    });
    bench.release();
    bench.until("saved", |bench| bench.saved().is_some());
    assert_eq!(bench.runs("download mkv"), 1);
    bench.assert_only_the_film_is_there();

    let mut bench = Bench::downloading("stays");
    bench.save_along();
    assert!(!bench.cache.yield_to_playback(), "the save wants it now");
    assert!(bench.first_download_runs());
}

#[test]
fn a_download_with_cookies_is_the_caches_alone() {
    let mut bench = Bench::of(Film {
        cookies: true,
        ..Film::new("cookies")
    });
    let share = bench.share();
    assert!(share.is_none(), "a save never uses the cookies");
    let job_id = bench.prepare(share);
    bench.confirm(job_id, "mkv");
    bench.until("the save downloads by itself", |bench| {
        bench.runs("download mkv") == 1
    });

    bench.private = true;
    bench.cache.set_private(true);
    bench.until("the cache stops", |bench| !bench.first_download_runs());
    bench.release();
    bench.until("saved", |bench| bench.saved().is_some());
    bench.assert_only_the_film_is_there();
}

#[test]
fn a_cache_that_stops_while_the_chooser_is_open_stops_its_download() {
    let mut bench = Bench::downloading("stops-early");
    let share = bench.share();
    let job_id = bench.prepare(share);
    bench.private = true;
    bench.cache.set_private(true);
    bench.until("the cache stops", |bench| !bench.first_download_runs());
    bench.confirm(job_id, "mkv");
    bench.release();
    bench.until("saved", |bench| bench.saved().is_some());
    assert_eq!(bench.saved(), Some(false));
    assert_eq!(bench.runs("download mkv"), 1);
    bench.assert_only_the_film_is_there();
}

#[test]
fn whatever_ends_the_cache_download_leaves_the_save_its_own() {
    type Leave = fn(&mut Bench);
    let ways: [(&str, Leave, &[&str]); 5] = [
        (
            "off",
            |bench| {
                bench.cache.set_enabled(false);
            },
            &[],
        ),
        (
            "cancel",
            |bench| assert!(bench.cache.cancel_by_viewer()),
            &["Replay download canceled"],
        ),
        ("disarm", |bench| bench.cache.disarm_generation(1), &[]),
        ("shutdown", |bench| bench.cache.shutdown(), &[]),
        (
            "private",
            |bench| {
                bench.private = true;
                bench.cache.set_private(true);
            },
            &[],
        ),
    ];
    for (name, leave, notices) in ways {
        let mut bench = Bench::downloading(name);
        bench.save_along();
        leave(&mut bench);
        assert!(!bench.cache.is_downloading(), "{name}");
        bench.poll_cache();
        bench.release();
        bench.until(name, |bench| bench.saved().is_some());

        // A session that became private meanwhile is not told where the file went.
        assert_eq!(bench.saved(), Some(!bench.private), "{name}");
        assert_eq!(bench.notices, notices, "{name}");
        assert_eq!(bench.runs("download"), 1);
        assert_eq!(bench.entries(), 0, "{name}");
        assert!(bench.names("cache/replay-cache/staging").is_empty());
        bench.assert_only_the_film_is_there();
    }
}

#[test]
fn clearing_the_cache_takes_nothing_from_a_save() {
    // While it downloads.
    let mut bench = Bench::downloading("clear-early");
    bench.save_along();
    bench.cache.clear_all().unwrap();
    bench.release();
    bench.until("both have it", |bench| {
        bench.saved().is_some() && bench.entries() == 1
    });
    assert_eq!(bench.runs("download"), 1);
    bench.assert_only_the_film_is_there();

    // When it is finished and the viewer still chooses where to save.
    let mut bench = Bench::downloading("clear-late");
    let share = bench.share();
    let job_id = bench.prepare(share);
    bench.release();
    bench.until("cached", |bench| bench.entries() == 1);
    bench.cache.clear_all().unwrap();
    assert_eq!(bench.entries(), 0);
    bench.confirm(job_id, "mkv");
    bench.until("saved", |bench| bench.saved().is_some());
    assert_eq!((bench.runs("download"), bench.entries()), (1, 0));
    bench.assert_only_the_film_is_there();
}

#[test]
fn the_download_ends_when_nobody_wants_it() {
    let mut bench = Bench::downloading("nobody");
    bench.save_along();
    bench.cache.set_enabled(false);
    assert!(bench.first_download_runs(), "the save still wants it");
    bench.save.cancel(None);
    bench.until("the save is canceled", Bench::canceled);
    assert!(!bench.first_download_runs());
    assert_eq!(bench.runs("download"), 1);
    assert!(bench.names("cache/replay-cache/staging").is_empty());
    assert!(bench.names("videos").is_empty());
}

#[test]
fn a_failure_of_the_cache_sends_the_save_to_one_download_of_its_own() {
    let mut bench = Bench::of(Film {
        ending: CACHE_FAILS,
        ..Film::new("cache-fails")
    });
    bench.save_along();
    bench.release();
    bench.until("saved", |bench| bench.saved().is_some());
    assert_eq!(bench.runs("download mkv"), 1);
    bench.assert_only_the_film_is_there();

    // The save says so when its own download fails too, and does not try for ever.
    let mut bench = Bench::of(Film {
        ending: "exit 1",
        ..Film::new("both-fail")
    });
    bench.save_along();
    bench.release();
    bench.until("the save failed", |bench| bench.failure().is_some());
    let message = bench.failure().unwrap();
    assert!(message.starts_with("yt-dlp download failed"), "{message}");
    assert_eq!(bench.runs("download mkv"), 1);
    assert!(bench.names("videos").is_empty());
}

#[test]
fn a_failure_while_the_chooser_is_open_does_not_cost_the_save() {
    let mut bench = Bench::of(Film {
        ending: CACHE_FAILS,
        ..Film::new("fails-early")
    });
    let share = bench.share();
    let job_id = bench.prepare(share);
    bench.release();
    bench.until("the cache knows", |bench| !bench.cache.is_downloading());
    bench.confirm(job_id, "mkv");
    bench.until("saved", |bench| bench.saved().is_some());
    assert_eq!(bench.runs("download mkv"), 1);
    bench.assert_only_the_film_is_there();
}

#[test]
fn what_is_certain_to_fail_again_is_not_tried_again() {
    let mut bench = Bench::of(Film {
        ending: r#"cp "$root/film.$kind" "$stage/media.$kind"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.$kind"
printf 'OKP-META\tone\t1.0\tNA\tnone\tpcm_s16le\tNA\tNA\ttrue\tis_live\tnone\n'
exit 0"#,
        ..Film::new("live")
    });
    bench.save_along();
    bench.release();
    bench.until("refused", |bench| bench.failure().is_some());
    assert!(bench.failure().unwrap().contains("live streams"));
    assert_eq!(bench.runs("download mkv"), 0);
    for message in [
        crate::media_download::DRM_UNSUPPORTED_MESSAGE,
        crate::media_download::TOOL_UNAVAILABLE,
    ] {
        assert!(matches!(
            super::SharedOutcome::failed(message.to_owned()),
            super::SharedOutcome::Failed { .. }
        ));
    }
}

#[test]
fn a_shared_copy_that_is_refused_or_damaged_is_downloaded_again() {
    type Spoil = fn(&Bench);
    let spoil: [(&str, Spoil); 2] = [
        ("quarantined", |bench| {
            let cache = bench.cache.opened().unwrap();
            let key = okp_core::replay_cache::replay_source_key(&bench.url);
            let copy = cache
                .pin_for_verification(&key, Some(SELECTOR))
                .unwrap()
                .unwrap();
            cache
                .quarantine_versioned(&key, Some(SELECTOR), copy.version(), true, "refused")
                .unwrap();
        }),
        ("damaged", |bench| {
            let files = bench.root.path().join("cache/replay-cache/files");
            for file in fs::read_dir(files).unwrap() {
                fs::write(file.unwrap().path(), b"damaged").unwrap();
            }
        }),
    ];
    for (name, spoil) in spoil {
        let mut bench = Bench::downloading(name);
        let share = bench.share();
        let job_id = bench.prepare(share);
        bench.release();
        bench.until("cached", |bench| bench.entries() == 1);
        bench.save.set_replay_cache(bench.cache.opened().cloned());
        spoil(&bench);
        bench.confirm(job_id, "mkv");
        bench.until(name, |bench| {
            bench.saved().is_some() || bench.failure().is_some()
        });
        assert_eq!(bench.failure(), None, "{name}");
        assert_eq!(bench.runs("download mkv"), 1, "{name}");
        bench.assert_only_the_film_is_there();
    }
}

#[test]
fn a_full_or_lost_disk_is_not_blamed_on_the_video() {
    for (name, trouble) in [
        (
            "full",
            "echo part > \"$out\"; echo 'No space left on device' >&2; exit 1",
        ),
        (
            "too-large",
            "echo part > \"$out\"; echo 'Error writing trailer: File too large' >&2; exit 1",
        ),
        ("lost", "rm -rf \"$root/videos\"; exit 1"),
    ] {
        let mut bench = Bench::downloading(name);
        bench.ffmpeg(trouble);
        let job_id = bench.save_along();
        bench.release();
        bench.until("asked again", |bench| bench.asked_again().is_some());
        assert_eq!(
            bench.asked_again(),
            Some((
                "The video could not be saved there; choose another place",
                "mkv"
            )),
            "{name}"
        );
        assert!(bench.files_beside_the_destination().is_empty(), "{name}");

        // Another disk takes it, without another download.
        bench.save.set_download_tools(Vec::new(), None);
        let other = bench.root.path().join("other");
        fs::create_dir(&other).unwrap();
        bench.confirm_at(job_id, &other.join("Film.mkv"));
        bench.until("saved", |bench| bench.saved().is_some());
        assert_eq!(bench.runs("download"), 1, "{name}");
        assert_eq!(bench.names("other"), ["Film.mkv"], "{name}");
    }
}

/// The packets of the picture and of the sound, without the times and the container.
fn packets(film: &Path) -> String {
    let hash = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(film)
        .args(["-map", "0:v:0", "-map", "0:a:0", "-c", "copy"])
        .args(["-f", "streamhash", "-"])
        .output()
        .unwrap();
    assert!(hash.status.success(), "{hash:?}");
    String::from_utf8(hash.stdout).unwrap()
}

#[test]
fn picture_and_sound_go_into_the_matroska_file_as_they_are() {
    for (name, kind) in [("from-mp4", "mp4"), ("from-webm", "webm")] {
        let mut bench = Bench::of(Film {
            kind,
            ..Film::new(name)
        });
        bench.save_along();
        bench.release();
        bench.until(name, |bench| bench.saved().is_some());
        assert_eq!(bench.runs("download"), 1, "{name}");
        let saved = bench.target("mkv");
        assert!(
            fs::read(&saved)
                .unwrap()
                .starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        );
        let page = bench.root.path().join(format!("film.{kind}"));
        assert_eq!(packets(&saved), packets(&page), "{name}");
        assert_eq!(bench.names("videos"), ["Film.mkv"], "{name}");
    }
}

#[test]
fn a_save_can_be_cancelled_while_the_matroska_file_is_made() {
    let mut bench = Bench::downloading("cancel-remux");
    bench.ffmpeg("echo part > \"$out\"; echo $$ > \"$root/remux\"; exec sleep 600");
    bench.save_along();
    bench.release();
    let remux = bench.root.path().join("remux");
    bench.until("ffmpeg runs", |_| {
        fs::read_to_string(&remux).is_ok_and(|pid| pid.ends_with('\n'))
    });
    bench.save.cancel(None);
    bench.until("the save is canceled", Bench::canceled);
    let pid = fs::read_to_string(&remux).unwrap();
    // SAFETY: signal zero only asks whether the process is there.
    assert_ne!(unsafe { libc::kill(pid.trim().parse().unwrap(), 0) }, 0);
    assert!(bench.names("videos").is_empty());
    assert_eq!((bench.runs("download"), bench.entries()), (1, 1));
}

#[test]
fn another_selection_or_address_is_another_download() {
    let mut bench = Bench::downloading("mismatch");
    let url = bench.url.clone();
    assert!(bench.cache.share_download(&url, Some("worst")).is_none());
    assert!(bench.cache.share_download(&url, None).is_none());
    let other = format!("{url}?t=5");
    assert!(bench.cache.share_download(&other, Some(SELECTOR)).is_none());

    let job_id = bench.prepare(None);
    bench.confirm(job_id, "mkv");
    bench.until("two downloads", |bench| bench.runs("download") == 2);
    bench.cache.cancel_active();
    bench.release();
    bench.until("saved", |bench| bench.saved().is_some());
    assert_eq!(bench.entries(), 0);
}

#[test]
fn a_private_save_does_not_join() {
    let mut bench = Bench::downloading("private-save");
    let share = bench.share();
    bench.private = true;
    let job_id = bench.prepare(share);
    assert!(bench.share().is_some(), "the place was given up");
    bench.confirm(job_id, "mkv");
    bench.until("two downloads", |bench| bench.runs("download") == 2);
    bench.release();
    bench.until("saved", |bench| bench.saved().is_some());
    assert_eq!(bench.saved(), Some(false));
}

#[test]
fn the_size_limit_of_the_cache_does_not_bind_the_save() {
    let mut bench = Bench::of(Film {
        capacity: 4096,
        ..Film::new("limit")
    });
    bench.save_along();
    bench.release();
    bench.until("saved", |bench| bench.saved().is_some());
    assert!(bench.log().contains("download mkv"), "{}", bench.log());
    assert_eq!(bench.entries(), 0);
    bench.assert_only_the_film_is_there();
}

#[test]
fn without_ffmpeg_the_viewer_is_asked_for_a_name_of_the_real_kind() {
    let mut bench = Bench::downloading("no-ffmpeg");
    bench
        .save
        .set_download_tools(Vec::new(), Some(PathBuf::from("/bin/false")));
    let job_id = bench.save_along();
    bench.release();
    bench.until("asked again", |bench| bench.asked_again().is_some());
    assert_eq!(bench.asked_again().unwrap().1, "wav");
    bench.confirm(job_id, "wav");
    bench.until("saved", |bench| bench.saved().is_some());
    assert_eq!(bench.runs("download"), 1);
    assert_eq!(
        fs::read(bench.target("wav")).unwrap(),
        fs::read(bench.root.path().join("film.wav")).unwrap()
    );
}

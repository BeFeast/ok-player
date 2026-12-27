//! A replay cache and a Save Video coordinator over one stand-in `yt-dlp` that logs every
//! run and holds the download until the test lets it go. Nothing asks the network.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use okp_core::page_facts::{self, PageFacts};
use okp_test_fixtures::write_executable;

use super::SharedReplayDownload;
use crate::replay_cache::SessionReplayCache;
use crate::save_video::{
    PrepareInput, SaveVideoActionResult, SaveVideoEvent, SaveVideoPhase, SessionSaveVideo,
};

const SELECTOR: &str = "best";
const ROOMY: u64 = 64 * 1024 * 1024;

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
    fn downloading(name: &str) -> Self {
        Self::with(name, ROOMY, "")
    }

    /// `ending` is what the stand-in does once released, before it writes a file.
    fn with(name: &str, capacity: u64, ending: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        for folder in ["videos", "data"] {
            fs::create_dir(root.path().join(folder)).unwrap();
        }
        for film in ["film.wav", "film.mkv"] {
            let made = Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i", "sine=d=1"])
                .args(["-c:a", "pcm_s16le"])
                .arg(root.path().join(film))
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
trap 'echo stopped >> "$root/log"; exit 143' TERM
kind=wav
stage=''
prev=''
for arg in "$@"; do
  [[ "$prev" == "--paths" ]] && stage="$arg"
  [[ "$prev" == "--remux-video" ]] && kind="$arg"
  prev="$arg"
done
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
        let target = self.target(extension).to_string_lossy().into_owned();
        let tool = self.root.path().join("yt-dlp");
        let (result, events) = self.save.confirm_destination(job_id, target, Some(tool));
        assert_eq!(result, SaveVideoActionResult::Started { job_id });
        self.events.extend(events);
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
    assert_eq!((bench.runs("download"), bench.runs("stopped")), (1, 0));
    assert_eq!(bench.notices, ["Replay ready for History"]);
    assert!(bench.saved().is_none() && bench.names("videos").is_empty());
}

#[test]
fn a_dismissed_chooser_gives_the_place_up() {
    let mut bench = Bench::downloading("dismissed");
    let share = bench.share();
    let job_id = bench.prepare(share);
    assert!(bench.share().is_none(), "one save has the place");
    assert!(!bench.cache.yield_to_playback(), "the save wants it now");
    bench.save.dismiss_picker(job_id, None);
    assert!(bench.share().is_some());
    assert_eq!(bench.runs("stopped"), 0);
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
        assert_eq!((bench.runs("download"), bench.runs("stopped")), (1, 0));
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
    bench.until("saved", |bench| bench.saved().is_some());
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
    assert_eq!(bench.runs("download"), 1);
    bench.assert_only_the_film_is_there();
}

#[test]
fn the_download_ends_when_nobody_wants_it() {
    let mut bench = Bench::downloading("nobody");
    bench.save_along();
    bench.cache.set_enabled(false);
    bench.save.cancel(None);
    bench.until("the save is canceled", Bench::canceled);
    assert_eq!((bench.runs("download"), bench.runs("stopped")), (1, 1));
    assert!(bench.names("cache/replay-cache/staging").is_empty());
    assert!(bench.names("videos").is_empty());
}

#[test]
fn a_failure_reaches_both() {
    let mut bench = Bench::with("fails", ROOMY, "exit 1");
    bench.save_along();
    bench.release();
    for _ in 0..40 {
        bench.poll_save();
        thread::sleep(Duration::from_millis(5));
    }
    bench.until("both know", |bench| {
        bench.failure().is_some() && !bench.cache.is_downloading()
    });
    let message = bench.failure().unwrap();
    assert!(message.starts_with("yt-dlp download failed"), "{message}");
    assert!(bench.names("videos").is_empty());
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
    let mut bench = Bench::with("limit", 4096, "");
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
    bench.until("asked again", |bench| {
        bench.events.iter().any(|event| {
            matches!(event, SaveVideoEvent::ChooseAgain { required_extension, .. }
                if required_extension == "wav")
        })
    });
    bench.confirm(job_id, "wav");
    bench.until("saved", |bench| bench.saved().is_some());
    assert_eq!(bench.runs("download"), 1);
    assert_eq!(
        fs::read(bench.target("wav")).unwrap(),
        fs::read(bench.root.path().join("film.wav")).unwrap()
    );
}

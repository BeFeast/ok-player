//! The real ffmpeg on small files made here, and scripts in its place for what goes wrong.
//! Nothing leaves this computer: every page has an address that is no YouTube video.

use std::os::unix::fs::PermissionsExt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use okp_core::page_facts::PageChapter;
use okp_core::save_export::{SAVE_STAGING_MANIFEST_FILENAME, SaveMediaPlan, SaveVideoSnapshot};
use okp_test_fixtures::write_executable;
use serde_json::Value;

use super::super::*;
use super::*;

const OFFLINE: PageSource = PageSource {
    look_up: |url| panic!("{url} was asked for"),
    cover: |_, _| Some(jpeg()),
};

fn jpeg() -> Vec<u8> {
    let mut bytes = io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(64, 36)
        .write_to(&mut bytes, image::ImageFormat::Jpeg)
        .unwrap();
    bytes.into_inner()
}

fn ffmpeg(args: &[&str]) -> Vec<u8> {
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y"])
        .args(args)
        .output()
        .expect("these tests need ffmpeg");
    assert!(output.status.success(), "{args:?}: {output:?}");
    output.stdout
}

/// Four seconds of picture and sound.
fn film(path: &Path) {
    let codecs: &[&str] = if path.extension().unwrap() == "webm" {
        &["-c:v", "libvpx", "-c:a", "libopus"]
    } else {
        &["-c:v", "mpeg4", "-c:a", "aac"]
    };
    let mut args = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc=s=64x36:r=10:d=4",
        "-f",
        "lavfi",
        "-i",
        "sine=d=4",
    ];
    args.extend(codecs);
    args.push(path.to_str().unwrap());
    ffmpeg(&args);
}

/// The packets of the picture and of the sound, without the times and the container.
fn packets(path: &Path) -> String {
    let path = path.to_str().unwrap();
    let args = [
        "-i",
        path,
        "-map",
        "0:v:0",
        "-map",
        "0:a:0",
        "-c",
        "copy",
        "-f",
        "streamhash",
        "-",
    ];
    String::from_utf8(ffmpeg(&args)).unwrap()
}

/// What ffmpeg reads in a file. The macOS checks have no ffprobe.
struct Facts {
    tags: Vec<(String, String)>,
    /// Where each chapter starts, in seconds, and its title.
    chapters: Vec<(f64, String)>,
    /// The line ffmpeg prints for each stream; its flags are at the end, in brackets.
    streams: Vec<String>,
}

fn probe(path: &Path) -> Facts {
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-i"])
        .arg(path)
        .args(["-f", "ffmetadata", "-"])
        .output()
        .expect("these tests need ffmpeg");
    assert!(output.status.success(), "{output:?}");
    let report = String::from_utf8(output.stderr).unwrap();
    let streams = report
        .lines()
        .take_while(|line| !line.starts_with("Output #"))
        .map(str::trim)
        .filter(|line| line.starts_with("Stream #"))
        .map(str::to_owned)
        .collect();

    let mut lines = vec![String::new()];
    let metadata = String::from_utf8(output.stdout).unwrap();
    let mut characters = metadata.chars();
    while let Some(character) = characters.next() {
        match character {
            '\n' => lines.push(String::new()),
            '\\' => lines.last_mut().unwrap().extend(characters.next()),
            _ => lines.last_mut().unwrap().push(character),
        }
    }
    let mut sections: Vec<Vec<(String, String)>> = vec![Vec::new()];
    for line in lines {
        if line == "[CHAPTER]" {
            sections.push(Vec::new());
        } else if let Some((key, value)) = line.split_once('=') {
            let fact = (key.to_ascii_lowercase(), value.to_owned());
            sections.last_mut().unwrap().push(fact);
        }
    }
    let mut sections = sections.into_iter();
    let tags = sections.next().unwrap();
    let chapters = sections
        .map(|chapter| {
            let (ticks, second) = value(&chapter, "timebase").split_once('/').unwrap();
            let [start, ticks, second] = [value(&chapter, "start"), ticks, second]
                .map(|number| number.parse::<f64>().unwrap());
            (start * ticks / second, value(&chapter, "title").to_owned())
        })
        .collect();
    Facts {
        tags,
        chapters,
        streams,
    }
}

fn value<'a>(facts: &'a [(String, String)], name: &str) -> &'a str {
    let found = facts.iter().find(|(key, _)| key == name);
    &found.unwrap_or_else(|| panic!("no {name} in {facts:?}")).1
}

fn page(url: &str) {
    let chapter = |start, title: &str| PageChapter {
        start,
        title: Some(title.to_owned()),
    };
    page_facts::remember(
        url,
        PageFacts {
            title: Some("The = film; #1".to_owned()),
            channel: Some("A channel".to_owned()),
            published: Some("2024-03-02".to_owned()),
            description: Some("First line\nSecond line".to_owned()),
            chapters: vec![chapter(0.0, "Beginning"), chapter(2.5, "End \\ конец")],
            ..PageFacts::default()
        },
    );
}

struct Bench {
    // Dropped first: it stops what still writes to the folder.
    save: SessionSaveVideo,
    root: tempfile::TempDir,
    source: PathBuf,
    target: PathBuf,
    url: String,
}

impl Bench {
    /// A finished `extension` file of the page `name`, ready to be saved.
    fn new(name: &str, extension: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        for folder in ["cache", "videos", "data"] {
            fs::create_dir(root.path().join(folder)).unwrap();
        }
        let source = root.path().join("cache").join(format!("a.{extension}"));
        film(&source);
        let mut save = SessionSaveVideo::new(Some(root.path().join("data")), Arc::new(|| {}));
        save.pages = OFFLINE;
        Self {
            save,
            source,
            target: root.path().join("videos").join(format!("film.{extension}")),
            url: format!("https://example.test/{name}"),
            root,
        }
    }

    /// Put a script in the place of ffmpeg. `$real` runs the real one.
    fn tool(&mut self, body: &str) {
        let path = self.root.path().join("ffmpeg");
        let log = self.root.path().join("log");
        write_executable(
            &path,
            format!(
                "#!/bin/sh\nlog='{}'\nfor out; do :; done\nout=\"${{out#file:}}\"\n\
                 case \" $* \" in *' -xerror '*) copy=1 ;; *) copy= ;; esac\n\
                 [ -n \"$copy\" ] && echo copy >> \"$log\"\n{body}\n",
                log.display()
            ),
        );
        self.save.set_download_tools(Vec::new(), Some(path));
    }

    /// How often the script wrote to its log: once for every copy, unless it does more.
    fn copies(&self) -> usize {
        fs::read_to_string(self.root.path().join("log"))
            .map(|log| log.lines().count())
            .unwrap_or(0)
    }

    fn start(&mut self) {
        let extension = self.source.extension().unwrap().to_str().unwrap();
        let prepared = PreparedJob {
            job_id: 1,
            snapshot: Box::new(SaveVideoSnapshot {
                original_url: self.url.clone(),
                title: "Name of the file".to_owned(),
                format_selector: None,
                private_at_start: false,
                media: SaveMediaPlan::ReadyCache {
                    source: self.source.clone(),
                    extension: extension.to_owned(),
                },
            }),
            source_guard: None,
            from_cache: true,
            share: None,
        };
        let request = SaveExportRequest::new(&self.url, &self.source, &self.target);
        let started = self.save.start_copy(prepared, request);
        assert!(started.is_ok());
    }

    /// Everything that happens until the save is over.
    fn finish(&mut self) -> Vec<SaveVideoEvent> {
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        let mut events = Vec::new();
        while Instant::now() < deadline {
            events.extend(self.save.poll(false));
            match events.last() {
                None | Some(SaveVideoEvent::Progress { .. }) => {
                    thread::sleep(Duration::from_millis(5));
                }
                Some(_) => return events,
            }
        }
        panic!("the save did not end: {events:?}");
    }

    fn wait_for_stage(&mut self, label: &str) {
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        loop {
            for event in self.save.poll(false) {
                match event {
                    SaveVideoEvent::Progress { stage_label, .. } if stage_label == label => return,
                    SaveVideoEvent::Progress { .. } => {}
                    other => panic!("no {label}: {other:?}"),
                }
            }
            assert!(Instant::now() < deadline, "no {label}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn save_as_saved(&mut self) -> Vec<SaveVideoEvent> {
        self.start();
        let events = self.finish();
        assert!(
            matches!(events.last(), Some(SaveVideoEvent::Saved { .. })),
            "{events:?}"
        );
        assert_eq!(
            self.videos(),
            [self.target.file_name().unwrap().to_str().unwrap()]
        );
        self.assert_no_journal();
        events
    }

    fn videos(&self) -> Vec<String> {
        fs::read_dir(self.root.path().join("videos"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    fn assert_no_journal(&self) {
        let journal = self
            .root
            .path()
            .join("data")
            .join(SAVE_STAGING_MANIFEST_FILENAME);
        let records = fs::read_to_string(journal)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .map_or(0, |manifest| manifest["entries"].as_array().unwrap().len());
        assert_eq!(records, 0);
    }

    fn assert_saved_as_it_was(&self) {
        assert!(fs::read(&self.source).unwrap() == fs::read(&self.target).unwrap());
    }

    /// Wait until the script wrote `running` with its process id.
    fn running(&self) -> libc::pid_t {
        let path = self.root.path().join("running");
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        loop {
            if let Some(pid) = fs::read_to_string(&path)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            assert!(Instant::now() < deadline, "ffmpeg was not started");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn is_running(pid: libc::pid_t) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Describes files like ffmpeg and copies nothing before it is killed.
fn endless(bench: &Bench) -> String {
    format!(
        "[ -z \"$copy\" ] && exec ffmpeg \"$@\"\nprintf part > \"$out\"\n\
         echo $$ > '{}'\nexec sleep 600",
        bench.root.path().join("running").display()
    )
}

#[test]
fn a_saved_video_carries_the_page_and_its_streams_are_untouched() {
    for extension in ["mkv", "mp4", "webm"] {
        let mut bench = Bench::new(&format!("whole-{extension}"), extension);
        page(&bench.url);

        let events = bench.save_as_saved();

        let Some(SaveVideoEvent::Saved { bytes, .. }) = events.last() else {
            unreachable!()
        };
        assert_eq!(*bytes, fs::metadata(&bench.target).unwrap().len());
        assert_eq!(
            packets(&bench.source),
            packets(&bench.target),
            "{extension}"
        );
        let saved = probe(&bench.target);
        let chapters = [(0.0, "Beginning"), (2.5, "End \\ конец")];
        assert_eq!(
            saved.chapters,
            chapters.map(|(start, title)| (start, title.to_owned())),
            "{extension}"
        );
        assert_eq!(value(&saved.tags, "title"), "The = film; #1");
        assert_eq!(value(&saved.tags, "artist"), "A channel");
        assert_eq!(value(&saved.tags, "date"), "2024-03-02");
        assert_eq!(value(&saved.tags, "description"), "First line\nSecond line");
        let pictures = saved
            .streams
            .iter()
            .filter(|stream| stream.ends_with("(attached pic)"))
            .count();
        assert_eq!(pictures, usize::from(extension != "webm"), "{extension}");
        // Nothing in the file says where the video came from.
        let content = fs::read(&bench.target).unwrap();
        if extension == "mp4" {
            let at = |name: &[u8]| content.windows(4).position(|here| here == name).unwrap();
            assert!(at(b"moov") < at(b"mdat"), "the index comes first");
        }
        for secret in [bench.url.as_str(), bench.root.path().to_str().unwrap()] {
            let found = content
                .windows(secret.len())
                .any(|at| at == secret.as_bytes());
            assert!(!found, "{extension}: {secret}");
        }
    }
}

#[test]
fn a_page_that_was_not_opened_is_read_once() {
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    static HOLD: Mutex<()> = Mutex::new(());
    let held = HOLD.lock().unwrap();
    let mut bench = Bench::new("closed", "mkv");
    bench.save.pages.look_up = |url| {
        ASKED.fetch_add(1, Ordering::SeqCst);
        drop(HOLD.lock());
        page(url);
        page_facts::recall(url)
    };
    bench.start();
    bench.wait_for_stage("Looking for chapters…");
    drop(held);

    let events = bench.finish();

    assert!(
        matches!(events.last(), Some(SaveVideoEvent::Saved { .. })),
        "{events:?}"
    );
    assert_eq!(probe(&bench.target).chapters.len(), 2);
    assert_eq!(ASKED.load(Ordering::SeqCst), 1);
}

#[test]
fn a_video_without_chapters_is_saved_as_it_is() {
    let mut known = Bench::new("none-known", "mkv");
    known.tool("echo asked >> \"$log\"\nexec ffmpeg \"$@\"");
    page_facts::remember(
        &known.url,
        PageFacts {
            title: Some("A clip".to_owned()),
            chapters_known: true,
            ..PageFacts::default()
        },
    );
    known.save_as_saved();
    known.assert_saved_as_it_was();
    assert_eq!(known.copies(), 0, "ffmpeg is not even asked about the file");

    let mut unanswered = Bench::new("none-answered", "mkv");
    unanswered.save.pages.look_up = |_| None;
    unanswered.save_as_saved();
    unanswered.assert_saved_as_it_was();
}

#[test]
fn a_video_is_saved_as_it_is_when_ffmpeg_fails_it() {
    for (name, body, copies) in [
        ("missing", None, 0),
        (
            "failing",
            Some("[ -z \"$copy\" ] && exec ffmpeg \"$@\"\nprintf broken > \"$out\"\nexit 1"),
            2, // with the picture and without it
        ),
        // A full disk stops it on the way, and a second try would only take as long.
        (
            "full",
            Some(
                "[ -z \"$copy\" ] && exec ffmpeg \"$@\"\n\
                 printf 'total_size=9\\nout_time_us=2000000\\n'\nexit 1",
            ),
            1,
        ),
        // It reports success, and the end of the video is gone.
        (
            "short",
            Some(
                "[ -z \"$copy\" ] && exec ffmpeg \"$@\"\n\
                 ffmpeg \"$@\" > /dev/null && mv \"$out\" \"$out.whole\" &&\n\
                 ffmpeg -v error -y -i \"$out.whole\" -t 1 -map 0:v:0 -map 0:a:0 -c copy \
                 -map_chapters 0 -f matroska \"$out\"; rm -f \"$out.whole\"",
            ),
            1,
        ),
        // It reports success, and the sound is gone.
        (
            "mute",
            Some(
                "[ -z \"$copy\" ] && exec ffmpeg \"$@\"\n\
                 ffmpeg \"$@\" > /dev/null && mv \"$out\" \"$out.whole\" &&\n\
                 ffmpeg -v error -y -i \"$out.whole\" -map 0:v:0 -c copy \
                 -f matroska \"$out\"; rm -f \"$out.whole\"",
            ),
            1,
        ),
    ] {
        let mut bench = Bench::new(&format!("ffmpeg-{name}"), "mkv");
        page(&bench.url);
        match body {
            Some(body) => bench.tool(body),
            None => bench
                .save
                .set_download_tools(Vec::new(), Some(PathBuf::from("/nowhere/ffmpeg"))),
        }

        bench.save_as_saved();

        bench.assert_saved_as_it_was();
        assert_eq!(bench.copies(), copies, "{name}");
    }
}

#[test]
fn a_picture_that_cannot_be_used_does_not_cost_the_chapters() {
    type Cover = fn(&str, &PageFacts) -> Option<Vec<u8>>;
    let none: Cover = |_, _| None;
    let broken: Cover = |_, _| Some(b"no picture".to_vec());
    for (name, cover) in [("no-cover", none), ("bad-cover", broken)] {
        for extension in ["mkv", "mp4"] {
            let mut bench = Bench::new(&format!("{name}-{extension}"), extension);
            page(&bench.url);
            bench.save.pages.cover = cover;

            bench.save_as_saved();

            let saved = probe(&bench.target);
            assert_eq!(saved.chapters.len(), 2, "{name}");
            assert_eq!(packets(&bench.source), packets(&bench.target), "{name}");
        }
    }
}

#[test]
fn a_file_that_brought_its_own_chapters_or_picture_is_saved_as_it_is() {
    for name in ["own-chapters", "own-picture"] {
        let mut bench = Bench::new(name, "mkv");
        page(&bench.url);
        bench.save_as_saved();
        let picture = bench.root.path().join("cover.jpg");
        fs::write(&picture, jpeg()).unwrap();
        let mut args = vec!["-i", bench.target.to_str().unwrap(), "-c", "copy"];
        args.extend(["-map", "0:v:0", "-map", "0:a:0"]);
        if name == "own-picture" {
            args.extend(["-map_chapters", "-1", "-attach", picture.to_str().unwrap()]);
            args.extend(["-metadata:s:t", "mimetype=image/jpeg"]);
        }
        args.push(bench.source.to_str().unwrap());
        ffmpeg(&args);
        fs::remove_file(&bench.target).unwrap();
        bench.tool("exec ffmpeg \"$@\"");

        bench.save_as_saved();

        bench.assert_saved_as_it_was();
        assert_eq!(bench.copies(), 0, "{name}");
    }
}

#[test]
fn subtitles_that_were_off_stay_off() {
    let mut bench = Bench::new("subtitles", "mkv");
    let folder = bench.root.path().join("cache");
    let (text, plain) = (folder.join("a.srt"), folder.join("plain.mkv"));
    fs::write(&text, "1\n00:00:00,000 --> 00:00:03,000\nHello\n").unwrap();
    fs::rename(&bench.source, &plain).unwrap();
    let text = text.to_str().unwrap();
    ffmpeg(&[
        "-i",
        plain.to_str().unwrap(),
        "-i",
        text,
        "-i",
        text,
        "-map",
        "0",
        "-map",
        "1",
        "-map",
        "2",
        "-c",
        "copy",
        "-disposition:s",
        "0",
        bench.source.to_str().unwrap(),
    ]);
    page(&bench.url);

    bench.save_as_saved();

    let saved = probe(&bench.target);
    let subtitles: Vec<bool> = saved
        .streams
        .iter()
        .filter(|stream| stream.contains(": Subtitle: "))
        .map(|stream| stream.contains("(default)"))
        .collect();
    assert_eq!(subtitles, [false, false]);
    assert_eq!(saved.chapters.len(), 2);
}

#[test]
fn the_progress_of_a_long_copy_is_shown() {
    let mut bench = Bench::new("progress", "mkv");
    page(&bench.url);
    let go = bench.root.path().join("go");
    bench.tool(&format!(
        "[ -z \"$copy\" ] && exec ffmpeg \"$@\"\n\
         printf 'total_size=1000\\nout_time_us=1000000\\nprogress=continue\\n'\n\
         while [ ! -e '{}' ]; do sleep 0.01; done\nexec ffmpeg \"$@\"",
        go.display()
    ));
    bench.start();

    let deadline = Instant::now() + crate::WAIT_LIMIT;
    let shown = loop {
        let events = bench.save.poll(false);
        if let Some(SaveVideoEvent::Progress {
            progress_fraction: Some(fraction),
            stage_label,
            downloaded_bytes,
            ..
        }) = events.into_iter().find(|event| {
            matches!(
                event,
                SaveVideoEvent::Progress { stage_label, progress_fraction: Some(_), .. }
                    if stage_label.starts_with("Saving with chapters")
            )
        }) {
            break (fraction, stage_label, downloaded_bytes);
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    };
    assert!((shown.0 - 0.25).abs() < 0.01, "{shown:?}");
    assert_eq!(
        (shown.1.as_str(), shown.2),
        ("Saving with chapters… 25%", 1000)
    );
    assert!(
        !bench.target.exists(),
        "an unfinished video has no name yet"
    );

    fs::write(go, "").unwrap();
    assert!(matches!(
        bench.finish().last(),
        Some(SaveVideoEvent::Saved { .. })
    ));
}

#[test]
fn a_cancelled_or_closed_save_stops_ffmpeg_and_leaves_nothing() {
    for close in [false, true] {
        let mut bench = Bench::new(&format!("stopped-{close}"), "mkv");
        page(&bench.url);
        let script = endless(&bench);
        bench.tool(&script);
        bench.start();
        let pid = bench.running();
        assert_eq!(bench.videos().len(), 2, "the unfinished file and the page");

        if close {
            // As the window does it, which then waits for the worker.
            bench.save.shutdown_detached().unwrap().join().unwrap();
        } else {
            bench.save.cancel(None);
            let events = bench.finish();
            assert!(
                matches!(events.last(), Some(SaveVideoEvent::Canceled { .. })),
                "{events:?}"
            );
        }

        assert!(!is_running(pid));
        assert_eq!(bench.videos(), [""; 0]);
        bench.assert_no_journal();
        assert!(bench.source.exists());
    }
}

/// What `script` in the place of ffmpeg makes of the copy of a video of four seconds, and the
/// progress it shows.
fn copy_with(script: &str, silence_limit: Duration) -> (Result<CopyEnd, Unsaved>, Vec<f64>) {
    let root = tempfile::tempdir().unwrap();
    let tool = root.path().join("ffmpeg");
    write_executable(&tool, format!("#!/bin/sh\n{script}\n"));
    let request = SaveExportRequest::new("https://example.test/copy", "a.mkv", "b.mkv");
    let save = ChapterSave {
        request: &request,
        title: "",
        ffmpeg: None,
        pages: OFFLINE,
        cancellation: &SaveExportCancellation::default(),
        journal: None,
        silence_limit,
    };
    let mut shown = Vec::new();
    let outcome = save.copy_streams(&tool, &[], 4.0, |fraction, _| shown.push(fraction));
    (outcome, shown)
}

#[test]
fn an_ffmpeg_that_only_repeats_itself_is_given_up() {
    // It would end by itself, and successfully, long after the limit.
    let script = "i=0\nwhile [ $i -lt 40 ]; do\n\
        printf 'total_size=9\\nout_time_us=2000000\\n'; sleep 0.5; i=$((i+1)); done";

    let (outcome, _) = copy_with(script, Duration::from_secs(2));

    assert!(matches!(outcome, Err(Unsaved::CopyInstead)));
}

#[test]
fn the_progress_never_goes_back() {
    // ffmpeg ends a file that has a cover with the time of the cover.
    let script = "printf 'out_time_us=1000000\\nout_time_us=N/A\\nout_time_us=3000000\\n'\n\
        printf 'out_time_us=40000\\nprogress=end\\n'";

    let (outcome, shown) = copy_with(script, SILENCE_LIMIT);

    assert!(matches!(outcome, Ok(CopyEnd::Finished)));
    assert_eq!(shown, [0.25, 0.75]);
}

#[test]
fn a_page_that_does_not_answer_does_not_hold_the_cancellation() {
    static HOLD: Mutex<()> = Mutex::new(());
    let held = HOLD.lock().unwrap();
    let mut bench = Bench::new("silent", "mkv");
    bench.save.pages.look_up = |_| {
        drop(HOLD.lock());
        None
    };
    bench.start();
    bench.wait_for_stage("Looking for chapters…");

    bench.save.cancel(None);

    let started = Instant::now();
    let events = bench.finish();
    assert!(
        matches!(events.last(), Some(SaveVideoEvent::Canceled { .. })),
        "{events:?}"
    );
    assert!(started.elapsed() < PAGE_LIMIT / 2);
    assert_eq!(bench.videos(), [""; 0]);
    drop(held);
}

#[test]
fn a_file_that_appears_meanwhile_is_kept_and_another_name_is_asked_for() {
    let mut bench = Bench::new("taken", "mkv");
    page(&bench.url);
    let target = bench.target.clone();
    bench.tool(&format!(
        "[ -n \"$copy\" ] && printf mine > '{}'\nexec ffmpeg \"$@\"",
        target.display()
    ));
    bench.start();

    let events = bench.finish();

    assert!(
        matches!(
            events.last(),
            Some(SaveVideoEvent::ChooseAgain { message, .. })
                if message == "A file appeared there; choose another name"
        ),
        "{events:?}"
    );
    assert_eq!(fs::read(&target).unwrap(), b"mine");
    assert_eq!(bench.videos(), ["film.mkv"]);
}

#[test]
fn an_unfinished_file_of_a_killed_player_is_recorded_for_the_next_start() {
    let mut bench = Bench::new("killed", "mkv");
    page(&bench.url);
    let script = endless(&bench);
    bench.tool(&script);
    bench.start();
    bench.running();

    let journal = bench
        .root
        .path()
        .join("data")
        .join(SAVE_STAGING_MANIFEST_FILENAME);
    let manifest: Value = serde_json::from_slice(&fs::read(journal).unwrap()).unwrap();
    let mut recorded: Vec<String> = manifest["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let path = Path::new(entry["staging_path"].as_str().unwrap());
            path.file_name().unwrap().to_str().unwrap().to_owned()
        })
        .collect();
    let mut present = bench.videos();
    recorded.sort();
    present.sort();
    assert_eq!(recorded, present);
    let partial = present.iter().find(|name| name.ends_with(".partial"));
    let path = bench.root.path().join("videos").join(partial.unwrap());
    let mode = fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "others can read the unfinished video");
}

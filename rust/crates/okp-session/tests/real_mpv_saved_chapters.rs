//! A file saved with the chapters of its page, opened by the real libmpv engine: the player shows
//! them without the page, and plays the video and not the cover.

mod common;

use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process::Command as Process;

use common::{engine_lock, headless_config, wait_for};
use okp_core::page_facts::{PageChapter, PageFacts};
use okp_core::save_remux::{
    MediaOutline, RemuxContainer, RemuxFiles, outline_args, page_ffmetadata, remux_args,
};
use okp_session::Session;
use okp_session::protocol::{Command, DispatchResult, MediaSource, SourceKind, Status};
use okp_test_fixtures::unique_temp_dir;

fn ffmpeg(args: impl IntoIterator<Item = impl AsRef<OsStr>>) {
    let output = Process::new("ffmpeg")
        .args(args)
        .output()
        .expect("this test needs ffmpeg");
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn a_saved_file_opens_with_its_chapters_and_not_with_its_cover() {
    let _engine = engine_lock();
    for (extension, container) in [
        ("mkv", RemuxContainer::Matroska),
        ("mp4", RemuxContainer::Mp4),
    ] {
        let root = unique_temp_dir("okp-session-saved-chapters");
        let at = |name: &str| root.path().join(name);
        let (source, cover) = (at(&format!("source.{extension}")), at("cover.jpg"));
        let picture = "testsrc=s=64x36:r=10:d=4 [out0]; sine=d=4 [out1]";
        let film = [
            "-y", "-f", "lavfi", "-i", picture, "-c:v", "mpeg4", "-c:a", "aac",
        ];
        ffmpeg(film.map(Path::new).into_iter().chain([source.as_path()]));
        let red = [
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=red:s=640x360",
            "-frames:v",
            "1",
        ];
        ffmpeg(red.map(Path::new).into_iter().chain([cover.as_path()]));
        let facts = PageFacts {
            chapters: vec![
                PageChapter {
                    start: 0.0,
                    title: Some("Beginning".to_owned()),
                },
                PageChapter {
                    start: 2.5,
                    title: Some("End".to_owned()),
                },
            ],
            ..PageFacts::default()
        };
        let metadata = at("page.txt");
        fs::write(&metadata, page_ffmetadata(&facts, "A film", 4.0).unwrap()).unwrap();
        let saved = at(&format!("saved.{extension}"));
        let outline = MediaOutline {
            streams: vec!["Video: mpeg4".to_owned(), "Audio: aac".to_owned()],
            ..MediaOutline::default()
        };
        ffmpeg(remux_args(
            container,
            &outline,
            &RemuxFiles {
                source: &source,
                metadata: &metadata,
                cover: Some(&cover),
                output: &saved,
            },
        ));
        let described = Process::new("ffmpeg")
            .args(outline_args(container, &saved))
            .output()
            .unwrap();
        let described = MediaOutline::parse(&String::from_utf8_lossy(&described.stderr));
        assert!(described.has_picture(), "{extension}: {described:?}");

        let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
        let opened = session.dispatch(&Command::Open {
            source: MediaSource {
                kind: SourceKind::Local,
                location: saved.to_string_lossy().into_owned(),
                path_bytes: None,
            },
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        });
        assert!(matches!(opened, DispatchResult::Accepted { .. }));

        assert!(
            wait_for(|| {
                let now = session.snapshot();
                now.status == Status::Paused && now.chapters.len() == 2 && now.video.is_some()
            }),
            "{extension}: {:?}",
            session.snapshot()
        );
        let now = session.snapshot();
        let titles: Vec<_> = now.chapters.iter().map(|c| c.title.as_deref()).collect();
        assert_eq!(titles, [Some("Beginning"), Some("End")], "{extension}");
        assert!((now.chapters[1].time - 2.5).abs() < 0.05, "{extension}");
        let video = now.video.unwrap();
        assert_eq!((video.width, video.height), (64, 36), "{extension}");
        assert_eq!(now.title.as_deref(), Some("A film"), "{extension}");
    }
}

//! Regression tests for Linux GTK YouTube Media Information (#1407).

use super::*;
use okp_core::url_resolver::UrlResolverMode;

const WATCH_SHORT: &str = "https://youtu.be/fixture1407?si=secret";
const WATCH_CANONICAL: &str = "https://www.youtube.com/watch?v=fixture1407";
const WATCH_SECOND: &str = "https://www.youtube.com/watch?v=fixture1408&token=private";
const SIGNED_STREAM: &str = "http://127.0.0.1:9/videoplayback?sig=private";

fn player_with_fake_yt_dlp(root: &Path, body: &str) -> Rc<RefCell<PlayerState>> {
    let executable = root.join("yt-dlp");
    let script = format!("#!/bin/sh\n{body}\n");
    okp_test_fixtures::write_executable(&executable, script);
    let mut state = PlayerState {
        mpv: Some(Mpv::new().unwrap()),
        history: history::HistoryStore::open_test(root.join("history.json")),
        ..PlayerState::default()
    };
    state
        .url_resolver
        .configure(
            UrlResolverMode::Executable,
            Some(executable.to_string_lossy().into_owned()),
            Some(5000),
        )
        .unwrap();
    Rc::new(RefCell::new(state))
}

fn settle(state: &Rc<RefCell<PlayerState>>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.borrow().url_resolver.is_resolving() {
        poll_url_resolution(state);
        assert!(Instant::now() < deadline, "Open URL failed to complete");
        std::thread::sleep(Duration::from_millis(5));
    }
    poll_url_resolution(state);
}

fn observed_stream_info(stream: &str) -> MediaInfo {
    let mut file = InfoSection::new("File");
    file.add("Container", "MP4");
    file.add("Duration", "10:25");
    file.add("Path", stream);
    MediaInfo {
        title: stream.to_owned(),
        path: Some(stream.to_owned()),
        sections: vec![file],
        tracks: vec![InfoTrack {
            id: 1,
            kind: TrackKind::Audio,
            selected: true,
            external: true,
            default: false,
            title: stream.to_owned(),
            detail: stream.to_owned(),
        }],
    }
}

#[test]
fn youtube_media_info_sheet_carries_description_link_and_watch_page_facts() {
    let root = tempfile::tempdir().unwrap();
    let expire = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 6 * 60 * 60;
    let stream_url = format!("{SIGNED_STREAM}&expire={expire}");
    let body = format!(
        r#"case "$*" in
  *fixture1407*) printf '%s\n' '{{"id":"fixture1407","title":"Concert Film","description":"  Opening notes\n\nhttps://example.org/notes  ","channel":"Stage Channel","upload_date":"20261220","view_count":1234567,"like_count":890,"categories":["Music"],"tags":["live","encore"],"url":"{stream_url}"}}' ;;
  *) printf '%s\n' '{{"id":"fixture1408","title":"Second Video","description":"   ","url":"{stream_url}"}}' ;;
esac"#
    );
    let state = player_with_fake_yt_dlp(root.path(), &body);

    assert_eq!(route_open_url_text(&state, WATCH_SHORT.to_owned()), None);
    settle(&state);

    let sheet = media_info_sheet_for_state(&state.borrow(), observed_stream_info(&stream_url));
    assert_eq!(sheet.title, "Concert Film");
    assert_eq!(sheet.path.as_deref(), Some(WATCH_CANONICAL));
    let yt = sheet
        .youtube
        .as_ref()
        .expect("YouTube sheet must carry watch page metadata");
    assert_eq!(yt.page_url, WATCH_CANONICAL);
    assert_eq!(
        yt.description.as_deref(),
        Some("Opening notes\n\nhttps://example.org/notes")
    );
    assert_eq!(yt.details.channel.as_deref(), Some("Stage Channel"));
    assert_eq!(yt.details.published.as_deref(), Some("2026-12-20"));
    assert_eq!(yt.details.view_count, Some(1_234_567));
    assert_eq!(yt.details.like_count, Some(890));
    assert_eq!(yt.details.categories, vec!["Music"]);
    assert_eq!(yt.details.tags, vec!["live", "encore"]);
    assert!(sheet.clipboard_text.contains(WATCH_CANONICAL));
    assert!(
        !sheet.clipboard_text.contains("sig=private")
            && !sheet.clipboard_text.contains("127.0.0.1")
            && !sheet.clipboard_text.contains("si=secret"),
        "signed stream URL and tracking query must never leak into Copy All: {}",
        sheet.clipboard_text
    );

    let about = YoutubeAboutViewModel::from_sheet(&sheet)
        .expect("verified YouTube sheet must project an About view model");
    assert_eq!(about.title, "Concert Film");
    assert_eq!(about.page_url, WATCH_CANONICAL);
    assert_eq!(about.channel.as_deref(), Some("Stage Channel"));
    assert_eq!(
        about.facts,
        vec![
            ("Published".to_owned(), "December 20, 2026".to_owned()),
            ("Views".to_owned(), "1,234,567".to_owned()),
            ("Likes".to_owned(), "890".to_owned()),
            ("Duration".to_owned(), "10:25".to_owned()),
        ]
    );
    assert_eq!(about.categories, vec!["Music"]);
    assert_eq!(about.tags, vec!["live", "encore"]);
    let links: Vec<_> = about
        .description
        .iter()
        .filter_map(|part| part.url.as_deref())
        .collect();
    assert_eq!(links, ["https://example.org/notes"]);

    // Switching to another YouTube video with empty description must not retain prior facts.
    assert_eq!(route_open_url_text(&state, WATCH_SECOND.to_owned()), None);
    settle(&state);
    let second = media_info_sheet_for_state(&state.borrow(), observed_stream_info(&stream_url));
    let second_yt = second
        .youtube
        .as_ref()
        .expect("second video still carries canonical YouTube link");
    assert_eq!(
        second_yt.page_url,
        "https://www.youtube.com/watch?v=fixture1408"
    );
    assert_eq!(second_yt.description, None);
    assert_eq!(second_yt.details.channel, None);
    assert!(second_yt.details.is_empty());
    let second_about = YoutubeAboutViewModel::from_sheet(&second)
        .expect("partial YouTube metadata still renders About cleanly");
    assert!(second_about.description.is_empty());
    assert_eq!(
        second_about.facts,
        vec![("Duration".to_owned(), "10:25".to_owned())]
    );
}

#[test]
fn non_youtube_network_stream_has_no_youtube_media_info_and_redacts_url() {
    let route = "http://127.0.0.1:9/movie.mp4?token=private";
    let state = PlayerState {
        current_url: Some(route.to_owned()),
        ..PlayerState::default()
    };
    let sheet = media_info_sheet_for_state(&state, observed_stream_info(route));
    assert_eq!(sheet.title, "Network media");
    assert_eq!(sheet.path, None);
    assert_eq!(sheet.youtube, None);
    assert_eq!(YoutubeAboutViewModel::from_sheet(&sheet), None);
    assert!(
        !sheet.clipboard_text.contains("token=private")
            && !sheet.clipboard_text.contains("127.0.0.1"),
        "private network URL must not appear in clipboard text: {}",
        sheet.clipboard_text
    );
}

#[test]
fn private_session_replay_does_not_leak_cached_youtube_details() {
    let root = tempfile::tempdir().unwrap();
    let expire = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 6 * 60 * 60;
    let stream_url = format!("{SIGNED_STREAM}&expire={expire}");
    let body = format!(
        r#"printf '%s\n' '{{"id":"fixture1407","title":"Cached Video","description":"Public description","channel":"Public Channel","upload_date":"20261220","view_count":55,"url":"{stream_url}"}}'"#
    );
    let state = player_with_fake_yt_dlp(root.path(), &body);
    assert_eq!(
        route_open_url_text(&state, WATCH_CANONICAL.to_owned()),
        None
    );
    settle(&state);

    // Simulate a disk replay in Private Session: no cached description or channel may leak.
    {
        let mut player = state.borrow_mut();
        player.private_session = true;
        player.url_resolver.set_private(true);
        player.resolved_youtube = None;
        player.replay_engine_path = Some(root.path().join("cached.mp4"));
    }
    let sheet = media_info_sheet_for_state(&state.borrow(), observed_stream_info(&stream_url));
    let yt = sheet
        .youtube
        .as_ref()
        .expect("canonical YouTube page URL remains valid for replay");
    assert_eq!(yt.page_url, WATCH_CANONICAL);
    assert_eq!(yt.description, None);
    assert!(yt.details.is_empty());
}

#[test]
fn description_markup_linkifies_http_urls_and_rejects_unsafe_schemes() {
    let raw = "Watch at https://example.org/a?x=1&y=2, or http://example.com/path(1).\n\
               1:20 Chorus, 20:00 later. <a href=\"okp-time:5\">x</a>\n\
               Ignore javascript:alert(1) and file:///etc/passwd and <script>tag</script>.";
    let markup = description_to_pango_markup(&okp_core::description_text::parts(raw, Some(600.0)));
    assert!(markup.contains(
        r#"<a href="https://example.org/a?x=1&amp;y=2">https://example.org/a?x=1&amp;y=2</a>,"#
    ));
    assert!(
        markup.contains(r#"<a href="http://example.com/path(1)">http://example.com/path(1)</a>."#)
    );
    assert!(markup.contains(r#"<a href="okp-time:80">1:20</a> Chorus, 20:00 later."#));
    assert_eq!(markup.matches("<a href=").count(), 3, "{markup}");
    assert!(!markup.contains("href=\"javascript:"));
    assert!(!markup.contains("href=\"file:"));
    assert!(markup.contains("&lt;script&gt;tag&lt;/script&gt;"));
}

#[test]
fn about_view_model_rejects_unverified_or_mismatched_youtube_page() {
    let mut sheet = media_info_sheet(&media_info_preview_sample(), None);
    sheet.youtube = okp_core::youtube_access::YoutubeVideo::from_page(
        WATCH_CANONICAL,
        None,
        Some("Spoofed description"),
    );
    // sheet.path is a local file path, not matching youtube.page_url
    assert_eq!(sheet.public_page(), None);
    assert_eq!(YoutubeAboutViewModel::from_sheet(&sheet), None);
}

#[test]
fn an_instagram_video_shows_its_author_text_and_page() {
    let root = tempfile::tempdir().unwrap();
    let state = player_with_fake_yt_dlp(
        root.path(),
        &format!(
            r#"printf '%s\n' '{{"id":"Cx1","title":"Video by some.one","description":"Look https://example.org/a","channel":"some.one","upload_date":"20261220","url":"{SIGNED_STREAM}"}}'"#
        ),
    );
    let reel = "https://www.instagram.com/reel/Cx1/?igsh=private";
    assert_eq!(route_open_url_text(&state, reel.to_owned()), None);
    settle(&state);
    let mut sheet =
        media_info_sheet_for_state(&state.borrow(), observed_stream_info(SIGNED_STREAM));
    sheet.describe(Some(20.0));
    let about = YoutubeAboutViewModel::from_sheet(&sheet).unwrap();
    assert_eq!(about.site, "Instagram");
    assert_eq!(about.page_url, "https://www.instagram.com/reel/Cx1");
    assert_eq!(about.channel.as_deref(), Some("some.one"));
    assert_eq!(
        about.channel_url.as_deref(),
        Some("https://www.instagram.com/some.one")
    );
    assert_eq!(about.facts[0].1, "December 20, 2026");
    assert_eq!(about.description[1].text, "https://example.org/a");
    assert!(!sheet.clipboard_text.contains("private"));
}

fn fetched_page(page_url: &str) -> Option<okp_core::youtube_access::YoutubeVideo> {
    Some(
        okp_core::youtube_access::YoutubeVideo::from_page(page_url, None, Some("Fetched text"))?
            .with_details(okp_core::youtube_access::YoutubeVideoDetails {
                channel: Some("Fetched Channel".to_owned()),
                view_count: Some(1234),
                ..Default::default()
            }),
    )
}

#[test]
fn replay_from_disk_shows_the_page_the_window_fetched() {
    let mut state = PlayerState {
        current_url: Some(WATCH_CANONICAL.to_owned()),
        replay_engine_path: Some(PathBuf::from("cached.mp4")),
        resolved_youtube: fetched_page(WATCH_CANONICAL),
        ..PlayerState::default()
    };
    let about = |state: &PlayerState| {
        YoutubeAboutViewModel::from_sheet(&media_info_sheet_for_state(
            state,
            observed_stream_info("cached.mp4"),
        ))
        .unwrap()
    };
    assert_eq!(about(&state).description[0].text, "Fetched text");
    assert_eq!(about(&state).channel.as_deref(), Some("Fetched Channel"));

    state.resolved_youtube = fetched_page("https://www.youtube.com/watch?v=fixture1408");
    assert!(about(&state).description.is_empty(), "another video's page");
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn open_window_shows_the_details_when_they_arrive() {
    on_gtk_thread(|| {
        let state = Rc::new(RefCell::new(PlayerState {
            current_url: Some(WATCH_CANONICAL.to_owned()),
            replay_engine_path: Some(PathBuf::from("cached.mp4")),
            ..PlayerState::default()
        }));
        let sheet = media_info_sheet_for_state(&state.borrow(), observed_stream_info("cached.mp4"));
        let load = |fetch, class: &str| {
            let scroller = gtk::ScrolledWindow::new();
            load_youtube_page(
                &scroller,
                &state,
                &sheet,
                Rc::new(StatusToast::new()),
                fetch,
                None,
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            while scroller.child().is_none() && Instant::now() < deadline {
                settle_main_loop(1);
                std::thread::sleep(Duration::from_millis(10));
            }
            descendants_with_class(scroller.upcast_ref(), class)
                .into_iter()
                .map(|label| label.downcast::<gtk::Label>().unwrap().text().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            load(|_| None, "okp-media-info-empty"),
            ["Could not load the description from YouTube."]
        );
        assert_eq!(state.borrow().resolved_youtube, None);
        assert_eq!(
            load(fetched_page, "okp-media-info-about-description"),
            ["Fetched text"]
        );
        // The next opening has them at once.
        assert_eq!(
            state.borrow().resolved_youtube,
            fetched_page(WATCH_CANONICAL)
        );

        // The extractor finished while the window was loading.
        let extracted = okp_core::youtube_access::YoutubeVideo::from_page(
            WATCH_CANONICAL,
            None,
            Some("Extracted text"),
        )
        .unwrap()
        .with_details(okp_core::youtube_access::YoutubeVideoDetails {
            categories: vec!["Music".to_owned()],
            ..Default::default()
        });
        state.borrow_mut().resolved_youtube = Some(extracted);
        assert_eq!(
            load(fetched_page, "okp-media-info-about-description"),
            ["Extracted text"]
        );
        let kept = state.borrow().resolved_youtube.clone().unwrap();
        assert_eq!(kept.details.categories, ["Music"]);
        assert_eq!(kept.details.channel.as_deref(), Some("Fetched Channel"));
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_click_on_a_time_code_seeks_and_opens_nothing() {
    on_gtk_thread(|| {
        let mut sheet = media_info_sheet(&media_info_preview_sample(), None);
        sheet.path = Some(WATCH_CANONICAL.to_owned());
        sheet.youtube = okp_core::youtube_access::YoutubeVideo::from_page(
            WATCH_CANONICAL,
            None,
            Some("1:20 Chorus"),
        );
        sheet.describe(Some(600.0));
        let sought = Rc::new(RefCell::new(Vec::new()));
        let seek = Rc::clone(&sought);
        let content = media_info_about_content(
            &YoutubeAboutViewModel::from_sheet(&sheet).unwrap(),
            None,
            Rc::new(StatusToast::new()),
            Rc::new(move |seconds| seek.borrow_mut().push(seconds)),
            None,
        );
        let label =
            descendants_with_class(content.upcast_ref(), "okp-media-info-about-description")
                .remove(0)
                .downcast::<gtk::Label>()
                .unwrap();
        assert_eq!(label.text(), "1:20 Chorus");
        assert!(label.emit_by_name::<bool>("activate-link", &[&"okp-time:80"]));
        assert_eq!(*sought.borrow(), [80]);
    });
}

#[test]
fn signed_next_updates_only_the_window_load_that_requested_it() {
    use serde_json::json;

    const PAGE: &str = "https://www.youtube.com/watch?v=fixture1953";
    const TITLE: &str = "Late GTK title";
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("signed-sample.wav");
    write_test_silence_wav(&path);
    let audio = root.path().join("signed-audio.wav");
    write_test_silence_wav(&audio);
    for (switch_load, switch_private) in [(false, false), (true, false), (false, true)] {
        let history_dir = tempfile::tempdir().unwrap();
        let history_path = history_dir.path().join("history.json");
        let source = PlaylistItem::Url(PAGE.to_owned());
        let options = [
            ("ao".to_owned(), "null".to_owned()),
            ("pause".to_owned(), "yes".to_owned()),
        ];
        let mut mpv = Mpv::new_headless_with_options(&options).unwrap();
        mpv.start_event_pump_without_audio_devices();
        let state = Rc::new(RefCell::new(PlayerState {
            mpv: Some(mpv),
            history: history::HistoryStore::open_test(history_path.clone()),
            ..PlayerState::default()
        }));
        let disk_title = || {
            let raw = fs::read_to_string(&history_path).unwrap();
            okp_core::history::History::load(&raw)
                .unwrap()
                .files
                .get(PAGE)
                .and_then(|entry| entry.title.clone())
        };
        crate::playlist_ops::record_progress_sample(
            &mut state.borrow_mut(),
            &source,
            &okp_mpv::PlaybackState {
                duration: Some(60.0),
                time_pos: Some(10.0),
                ..Default::default()
            },
            history::PlaybackPreferences::default(),
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set("Saved GTK title".to_owned()),
        );
        state.borrow_mut().history.written();
        remember_loaded_url_source(&state, PAGE.to_owned());
        let mut stream = okp_core::url_resolver::parse_yt_dlp_json(
            r#"{"duration":60,"url":"http://127.0.0.1:9/video.wav"}"#,
            PAGE,
        )
        .unwrap();
        stream.media_url = path.to_str().unwrap().to_owned();
        stream.audio_url = Some(audio.to_str().unwrap().to_owned());
        let player_reply = json!({
            "storyboards": { "playerStoryboardSpecRenderer": { "spec":
                "https://i.ytimg.com/sb/fixture1953/storyboard3_L$L/$N.jpg?sqp=fixture|48#27#100#10#10#0#default#rs$a0|160#90#30#5#5#2000#M$M#rs$a1"
            }}
        });
        let finish_next =
            state
                .borrow_mut()
                .url_resolver
                .queue_signed_open_fixture(0, stream, player_reply);
        poll_url_resolution(&state);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !state
            .borrow()
            .mpv
            .as_ref()
            .unwrap()
            .observed_playback_state()
            .duration
            .is_some_and(|duration| duration > 0.0)
        {
            assert!(Instant::now() < deadline, "fixture did not load");
            std::thread::sleep(Duration::from_millis(5));
        }
        while !state
            .borrow()
            .mpv
            .as_ref()
            .unwrap()
            .observed_media_info()
            .is_some_and(|info| info.title == "YouTube")
        {
            assert!(
                Instant::now() < deadline,
                "engine did not expose the display-only title"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        history_media_loaded(&state);
        state.borrow_mut().history.written();
        assert_eq!(disk_title().as_deref(), Some("Saved GTK title"));
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Loading;

        if switch_load {
            // Same page, new engine entry: matching the watch URL alone is insufficient.
            let mut state = state.borrow_mut();
            let entry = state.mpv.as_ref().unwrap().load_file_async(&path).unwrap();
            assert!(entry.is_some());
            assert_ne!(entry, state.current_engine_entry);
            state.current_engine_entry = entry;
        }
        if switch_private {
            let mut state = state.borrow_mut();
            crate::playback::set_private_session(&mut state, true);
            crate::playback::set_private_session(&mut state, false);
        }
        finish_next(json!({
            "contents": {"twoColumnWatchNextResults":{"results":{"results":{"contents":[
                {"videoPrimaryInfoRenderer":{"title":{"simpleText":TITLE}}},
                {"videoSecondaryInfoRenderer":{
                    "owner":{"videoOwnerRenderer":{"title":{"simpleText":"Late channel"}}},
                    "attributedDescription":{"content":"Late description"}
                }}
            ]}}}},
            "playerOverlays":{"chapters":[
                {"chapterRenderer":{"timeRangeStartMillis":"0","title":{"simpleText":"Opening"}}},
                {"chapterRenderer":{"timeRangeStartMillis":"250","title":{"simpleText":"Encore"}}}
            ]}
        }));
        // A ready reply must wait for FileLoaded even for the correct entry.
        poll_url_resolution(&state);
        assert_ne!(current_media_title(&state.borrow()), TITLE);
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        poll_url_resolution(&state);

        state.borrow_mut().history.written();
        let player = state.borrow();
        let sheet = media_info_sheet_for_state(&player, observed_stream_info(SIGNED_STREAM));
        let youtube = sheet.youtube.unwrap();
        if switch_load || switch_private {
            assert_ne!(sheet.title, TITLE);
            assert_ne!(youtube.details.channel.as_deref(), Some("Late channel"));
            assert_ne!(youtube.description.as_deref(), Some("Late description"));
            assert!(player.storyboard.is_none());
            assert!(player.mpv.as_ref().unwrap().observed_chapters().is_empty());
        } else {
            assert_eq!(disk_title().as_deref(), Some(TITLE));
            assert_eq!(current_media_title(&player), TITLE);
            assert_eq!(sheet.title, TITLE);
            assert_eq!(youtube.details.channel.as_deref(), Some("Late channel"));
            assert_eq!(youtube.description.as_deref(), Some("Late description"));
            assert!(
                player.storyboard.is_some(),
                "chapter previews need a storyboard"
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            let mpv = player.mpv.as_ref().unwrap();
            let chapters = loop {
                let chapters = mpv.observed_chapters();
                if !chapters.is_empty() {
                    break chapters;
                }
                assert!(
                    Instant::now() < deadline,
                    "mpv did not see the late chapters"
                );
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!(chapters.len(), 2);
            assert_eq!(chapters[1].title.as_deref(), Some("Encore"));
        }
    }
}

fn signed_test_player(root: &Path) -> Rc<RefCell<PlayerState>> {
    let state = player_with_fake_yt_dlp(root, "exit 1");
    let mut mpv = Mpv::new_headless_with_options(&[
        ("ao".to_owned(), "null".to_owned()),
        ("pause".to_owned(), "yes".to_owned()),
    ])
    .unwrap();
    mpv.start_event_pump_without_audio_devices();
    state.borrow_mut().mpv = Some(mpv);
    state
}

fn delay_signed_next(
    state: &Rc<RefCell<PlayerState>>,
    root: &Path,
    page: &str,
) -> impl FnOnce() + use<> {
    let path = root.join("video.wav");
    let audio = root.join("audio.wav");
    write_test_silence_wav(&path);
    write_test_silence_wav(&audio);
    let mut stream = okp_core::url_resolver::parse_yt_dlp_json(
        r#"{"duration":60,"url":"http://127.0.0.1:9/video.wav"}"#,
        page,
    )
    .unwrap();
    stream.media_url = path.to_str().unwrap().to_owned();
    stream.audio_url = Some(audio.to_str().unwrap().to_owned());
    let mut player = state.borrow_mut();
    // Replace the resolver's in-flight extractor with the signed fixture.
    player.url_resolver.cancel();
    let request_id = player.source_generation;
    let finish =
        player
            .url_resolver
            .queue_signed_open_fixture(request_id, stream, serde_json::json!({}));
    move || {
        finish(serde_json::json!({
            "contents":{"twoColumnWatchNextResults":{"results":{"results":{"contents":[
                {"videoPrimaryInfoRenderer":{"title":{"simpleText":"Late queued title"}}}
            ]}}}},
            "playerOverlays":{"chapters":[
                {"chapterRenderer":{"timeRangeStartMillis":"0","title":{"simpleText":"Opening"}}},
                {"chapterRenderer":{"timeRangeStartMillis":"250","title":{"simpleText":"Encore"}}}
            ]}
        }))
    }
}

fn load_signed_fixture(state: &Rc<RefCell<PlayerState>>) {
    poll_url_resolution(state);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut loaded = false;
    loop {
        {
            let player = state.borrow();
            let mpv = player.mpv.as_ref().unwrap();
            loaded |= mpv
                .take_lifecycle_events()
                .into_iter()
                .any(|event| matches!(event, okp_mpv::MpvEvent::FileLoaded { .. }));
            if loaded
                && mpv
                    .observed_media_info()
                    .is_some_and(|info| info.title == "YouTube")
            {
                break;
            }
        }
        assert!(Instant::now() < deadline, "signed fixture did not load");
        std::thread::sleep(Duration::from_millis(5));
    }
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(state);
}

#[test]
fn signed_next_survives_clear_history_and_does_not_restore_a_removed_entry() {
    let root = tempfile::tempdir().unwrap();
    let state = signed_test_player(root.path());
    assert_eq!(
        route_open_url_text(&state, WATCH_CANONICAL.to_owned()),
        None
    );
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(&state);
    let source = PlaylistItem::Url(WATCH_SECOND.to_owned());
    assert_eq!(
        queue_playlist_items(&state, vec![source.clone()], QueueInsertMode::Append),
        QueueOutcome::Queued(1)
    );
    assert_eq!(
        crate::playback::clear_history_state(&mut state.borrow_mut()).unwrap(),
        1
    );

    assert!(navigate_playlist(&state, 1));
    assert_eq!(
        current_history_source(&state.borrow()),
        Some(source.clone())
    );
    let finish = delay_signed_next(&state, root.path(), WATCH_SECOND);
    load_signed_fixture(&state);

    assert!(
        state
            .borrow_mut()
            .history
            .remove_source_persisted(&source, true)
            .unwrap()
    );
    finish();
    poll_url_resolution(&state);
    assert_eq!(current_media_title(&state.borrow()), "Late queued title");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let chapters = state.borrow().mpv.as_ref().unwrap().observed_chapters();
        if chapters.len() == 2 {
            assert_eq!(chapters[1].title.as_deref(), Some("Encore"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "late chapters did not reach the engine"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    state.borrow_mut().history.written();
    assert_eq!(
        history::HistoryStore::open_test(root.path().join("history.json")).entry_count(),
        0
    );
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn open_media_information_updates_title_and_clipboard_after_signed_next() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let state = signed_test_player(root.path());
        remember_loaded_url_source(&state, WATCH_CANONICAL.to_owned());
        let finish = delay_signed_next(&state, root.path(), WATCH_CANONICAL);
        load_signed_fixture(&state);
        // Supply the About facts locally, so opening the dialog never fetches them.
        state.borrow_mut().resolved_youtube = fetched_page(WATCH_CANONICAL);
        let app = test_application();
        let parent = gtk::ApplicationWindow::builder().application(&app).build();
        open_media_info_window(&parent, &state, Rc::new(StatusToast::new()));
        let window = existing_companion_window(&state, CompanionWindowKind::MediaInfo).unwrap();
        let widget = |class| descendants_with_class(window.upcast_ref(), class).remove(0);
        let subtitle = widget("okp-media-info-subtitle")
            .downcast::<gtk::Label>()
            .unwrap();
        let about = widget("okp-media-info-about-title")
            .downcast::<gtk::Label>()
            .unwrap();
        let copy = widget("okp-media-info-copy")
            .downcast::<gtk::Button>()
            .unwrap();
        assert_eq!(subtitle.text(), "YouTube");
        finish();
        poll_url_resolution(&state);
        let deadline = Instant::now() + Duration::from_secs(3);
        while subtitle.text() != "Late queued title" {
            assert!(
                Instant::now() < deadline,
                "details window retained the old title"
            );
            settle_main_loop(1);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(about.text(), subtitle.text());
        copy.emit_clicked();
        let context = glib::MainContext::default();
        let clipboard = gdk::Display::default().unwrap().clipboard();
        let copied = context.block_on(async {
            glib::timeout_future(Duration::from_millis(600)).await;
            clipboard.read_text_future().await.unwrap().unwrap()
        });
        assert!(copied.contains("Late queued title"), "{copied}");
        window.close();
    });
}

//! Tracks and subtitles over the real libmpv: subtitle files named after the
//! media load with it, an added file becomes the subtitle track, and the delay
//! and size keys reach the engine, with the core's labels and readouts in the
//! `tracks` query.

mod common;

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use common::{engine_lock, headless_config, wait_for, write_media_fixture, write_tone};
use okp_session::Session;
use okp_session::protocol::{
    Command, DispatchResult, Event, MediaSource, MpvOption, Query, QueryResult, SourceKind, Status,
    SubtitleAction, TrackKind, TracksView,
};
use okp_test_fixtures::unique_temp_dir;

const CUE: &str = "1\n00:00:00,000 --> 00:00:02,000\nA line\n\n";

fn tracks(session: &Session) -> TracksView {
    match session.query(&Query::Tracks {}) {
        QueryResult::Tracks { tracks } => tracks,
        other => panic!("not a tracks reply: {other:?}"),
    }
}

fn subtitle_count(session: &Session) -> usize {
    session
        .snapshot()
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .count()
}

fn accepted(reply: DispatchResult) {
    assert!(
        matches!(reply, DispatchResult::Accepted { .. }),
        "the session refused: {reply:?}"
    );
}

fn open(session: &Session, media: &Path) {
    let target = media.to_string_lossy().into_owned();
    accepted(session.dispatch(&Command::Open {
        source: MediaSource {
            kind: SourceKind::Local,
            location: target.clone(),
            path_bytes: None,
        },
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    }));
    assert!(
        wait_for(|| {
            let snapshot = session.snapshot();
            matches!(snapshot.status, Status::Playing | Status::Paused)
                && snapshot
                    .source
                    .as_ref()
                    .is_some_and(|source| source.location == target)
        }),
        "the fixture never loaded"
    );
}

#[test]
fn subtitle_files_named_after_the_media_load_with_it_and_an_added_one_is_selected() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-tracks");
    let media = write_media_fixture(root.path());
    // `movie.edl` is the media: the same stem, with and without a language,
    // loads with it; another name does not.
    for name in ["movie.srt", "movie.en.srt", "other.srt"] {
        fs::write(root.path().join(name), CUE).expect("the subtitle fixture is written");
    }
    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    open(&session, &media);
    assert!(
        wait_for(|| subtitle_count(&session) == 2),
        "the two same-stem files did not load: {:?}",
        session.snapshot().tracks
    );
    let view = tracks(&session);
    assert_eq!(view.subtitles[1].label, "movie.srt · SRT · External");
    assert_eq!(view.subtitles[2].label, "English · SRT · External");
    for row in &view.subtitles[1..] {
        assert!(
            row.label.ends_with(" · SRT · External"),
            "{:?} is not marked as an external SRT",
            row.label
        );
    }
    let languages: Vec<_> = session
        .snapshot()
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .map(|track| track.lang.clone())
        .collect();
    assert!(
        languages.contains(&Some("en".to_owned())),
        "the language of movie.en.srt comes from its name: {languages:?}"
    );
    let stem_ids: Vec<_> = view.subtitles[1..]
        .iter()
        .filter_map(|row| row.id)
        .collect();
    assert!(
        view.audio.iter().any(|row| row.selected),
        "{:?}",
        view.audio
    );

    let added = unique_temp_dir("okp-session-tracks-added");
    let extra = added.path().join("Commentary.srt");
    fs::write(&extra, CUE).expect("the added subtitle is written");
    accepted(session.dispatch(&Command::AddSubtitle {
        path: extra.to_string_lossy().into_owned(),
    }));
    assert!(
        wait_for(|| subtitle_count(&session) == 3),
        "the added file never became a track: {:?}",
        session.snapshot().tracks
    );
    assert!(
        wait_for(|| {
            let view = tracks(&session);
            let selected: Vec<_> = view.subtitles.iter().filter(|row| row.selected).collect();
            selected.len() == 1
                && selected[0].id.is_some_and(|id| !stem_ids.contains(&id))
                && selected[0].label.ends_with(" · SRT · External")
        }),
        "the added file is not the selected subtitle: {:?}",
        tracks(&session).subtitles
    );

    // In the background as well: the name, and a UTF-16 file whose track is loaded twice.
    let utf_16 = added.path().join("Another.Film.rus.srt");
    let bytes = [0xff, 0xfe]
        .into_iter()
        .chain(CUE.encode_utf16().flat_map(u16::to_le_bytes));
    fs::write(&utf_16, bytes.collect::<Vec<_>>()).expect("the UTF-16 subtitle is written");
    accepted(session.dispatch(&Command::AddSubtitle {
        path: utf_16.to_string_lossy().into_owned(),
    }));
    assert!(
        wait_for(|| tracks(&session)
            .subtitles
            .iter()
            .any(|row| row.selected && row.label == "Russian · SRT · External")),
        "{:?}",
        tracks(&session).subtitles
    );
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(subtitle_count(&session), 4, "one track of each file");

    accepted(session.dispatch(&Command::SelectTrack {
        kind: TrackKind::Subtitle,
        id: None,
    }));
    assert!(
        wait_for(|| tracks(&session).subtitles[0].selected),
        "subtitles Off is not selected after turning them off"
    );
    // Selecting a discovered file reuses that track.
    accepted(session.dispatch(&Command::AddSubtitle {
        path: root.path().join("movie.srt").to_string_lossy().into_owned(),
    }));
    assert!(
        wait_for(|| {
            subtitle_count(&session) == 4
                && tracks(&session)
                    .subtitles
                    .iter()
                    .any(|row| row.selected && row.id.is_some_and(|id| stem_ids.contains(&id)))
        }),
        "an existing same-stem subtitle was duplicated instead of selected: {:?}",
        session.snapshot().tracks
    );
    let errors: Vec<_> = session
        .drain_events()
        .into_iter()
        .filter(|event| matches!(event, Event::Error { .. }))
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    drop(session);
    added.close().expect("fixture directory is removed");
    root.close().expect("fixture directory is removed");
}

#[test]
fn tagged_sidecars_supply_real_mpv_titles_languages_and_preferred_selection() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-tagged-sidecars");
    let stem = "A Serious Man (2009) {tmdb-12573}";
    let movie = root.path().join(format!("{stem}.mp4"));
    fs::rename(write_media_fixture(root.path()), &movie).unwrap();
    for suffix in ["en.hi.srt", "he.srt", "ru.hi.srt", "extended.en.srt"] {
        fs::write(root.path().join(format!("{stem}.{suffix}")), CUE).unwrap();
    }
    fs::write(root.path().join("movie.nfo"), "<movie/>").unwrap();
    let mut config = headless_config(root.path());
    config.mpv_options.push(MpvOption {
        name: "slang".to_owned(),
        value: "rus,en".to_owned(),
    });
    let session = Session::new(&config).expect("libmpv starts");
    open(&session, &movie);
    assert!(
        wait_for(|| subtitle_count(&session) == 3),
        "the three tagged sidecars did not load: {:?}",
        session.snapshot().tracks
    );
    let snapshot = session.snapshot();
    let subtitles: Vec<_> = snapshot
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .collect();
    let reported: Vec<_> = subtitles
        .iter()
        .map(|track| {
            (
                track.title.as_deref(),
                track.lang.as_deref(),
                track.external,
                track.selected,
            )
        })
        .collect();
    assert_eq!(
        reported,
        [
            (Some("English (SDH)"), Some("en"), true, false),
            (Some("Hebrew"), Some("he"), true, false),
            (Some("Russian (SDH)"), Some("rus"), true, true),
        ]
    );
    let view = tracks(&session);
    let labels: Vec<_> = view
        .subtitles
        .iter()
        .map(|row| row.label.as_str())
        .collect();
    assert_eq!(
        labels,
        [
            "Off",
            "English (SDH) · SRT · External",
            "Hebrew · SRT · External",
            "Russian (SDH) · SRT · External",
        ]
    );
    assert!(view.subtitles[3].selected);

    open(&session, &common::tone_fixture(root.path()));
    assert!(
        wait_for(|| subtitle_count(&session) == 0),
        "the next file kept stale subtitle tracks: {:?}",
        session.snapshot().tracks
    );
}

#[test]
fn the_delay_and_size_keys_reach_libmpv_and_the_readouts_follow() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-subtitle-keys");
    let media = write_media_fixture(root.path());
    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    open(&session, &media);
    let invoke = |id: &str| session.dispatch(&Command::InvokeCommand { id: id.to_owned() });
    // What libmpv itself reports, not the value the session asked for: the
    // readouts lead with that one until the report arrives.
    let reported_delay =
        |seconds: f64| wait_for(|| (session.snapshot().subtitle_delay - seconds).abs() < 0.000_5);
    let reported_scale = |scale: f64| {
        wait_for(|| {
            tracks(&session)
                .subtitle_scale
                .reported
                .is_some_and(|reported| (reported - scale).abs() < 0.000_5)
        })
    };

    accepted(invoke("subtitle-delay-forward"));
    assert_eq!(tracks(&session).subtitle_delay.label, "+50 ms");
    assert!(
        reported_delay(0.05),
        "libmpv never reported the delay: {}",
        session.snapshot().subtitle_delay
    );
    accepted(invoke("subtitle-delay-back"));
    accepted(invoke("subtitle-delay-back"));
    assert_eq!(tracks(&session).subtitle_delay.label, "-50 ms");
    assert!(
        reported_delay(-0.05),
        "libmpv never reported the delay: {}",
        session.snapshot().subtitle_delay
    );

    accepted(invoke("subtitle-size-up"));
    assert_eq!(tracks(&session).subtitle_scale.label, "110%");
    assert!(
        reported_scale(1.1),
        "libmpv never reported the size: {:?}",
        tracks(&session).subtitle_scale
    );
    for _ in 0..40 {
        accepted(invoke("subtitle-size-up"));
    }
    assert_eq!(
        tracks(&session).subtitle_scale.label,
        "400%",
        "the size stops at the core's maximum"
    );
    assert!(
        reported_scale(4.0),
        "libmpv never reported the maximum size: {:?}",
        tracks(&session).subtitle_scale
    );
    accepted(session.dispatch(&Command::SetSubtitleScale { scale: 1.0 }));
    accepted(invoke("subtitle-size-down"));
    assert_eq!(tracks(&session).subtitle_scale.label, "90%");
    assert!(
        reported_scale(0.9),
        "libmpv never reported the smaller size: {:?}",
        tracks(&session).subtitle_scale
    );
    let shown = tracks(&session).subtitle_scale;
    assert_eq!(
        (shown.label.as_str(), shown.reported),
        ("90%", Some(shown.value)),
        "once reported, libmpv's value is the one shown"
    );

    let errors: Vec<_> = session
        .drain_events()
        .into_iter()
        .filter(|event| matches!(event, Event::Error { .. }))
        .collect();
    assert!(errors.is_empty(), "libmpv refused: {errors:?}");
    drop(session);
    root.close().expect("fixture directory is removed");
}

#[test]
fn a_subtitle_file_libmpv_cannot_read_is_reported_against_its_command() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-missing-subtitle");
    let media = write_media_fixture(root.path());
    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    open(&session, &media);
    let missing = root.path().join("missing.srt");
    let DispatchResult::Accepted { request_id } = session.dispatch(&Command::AddSubtitle {
        path: missing.to_string_lossy().into_owned(),
    }) else {
        panic!("the session refused a subtitle path")
    };
    let mut reported = false;
    assert!(
        wait_for(|| {
            reported |= session.drain_events().into_iter().any(|event| {
                matches!(event, Event::Error { request_id: Some(id), .. } if id == request_id)
            });
            reported
        }),
        "no error answered the add of a missing file"
    );
    assert_eq!(subtitle_count(&session), 0);
    drop(session);
    root.close().expect("fixture directory is removed");
}

#[test]
fn subtitle_settings_language_autoload_secondary_and_style_apply_on_real_libmpv() {
    use okp_session::protocol::{SubtitleAction, SubtitleActionResult};

    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-m15-subtitles");
    let media_dir = root.path().join("media");
    std::fs::create_dir_all(&media_dir).expect("create media dir");
    let media = write_media_fixture(&media_dir);
    let stem = media.file_stem().unwrap().to_string_lossy().into_owned();
    let en_srt = media_dir.join(format!("{stem}.en.srt"));
    let ru_srt = media_dir.join(format!("{stem}.ru.srt"));
    std::fs::write(
        &en_srt,
        "1\n00:00:00,500 --> 00:00:02,000\nEnglish line\n\n\
         2\n00:00:03,000 --> 00:00:05,000\nSecond English cue\n",
    )
    .expect("write en srt");
    std::fs::write(
        &ru_srt,
        "1\n00:00:00,500 --> 00:00:02,000\nRussian line\n\n\
         2\n00:00:03,000 --> 00:00:05,000\nSecond Russian cue\n",
    )
    .expect("write ru srt");

    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");

    // 1. Disable external sidecar auto-load -> opening media must not load the sidecars.
    let disabled = session.dispatch(&Command::Subtitles {
        action: SubtitleAction::UpdateSettings {
            scale: None,
            position: None,
            style: None,
            default_language: None,
            clear_default_language: false,
            auto_load_external: Some(false),
        },
    });
    assert!(matches!(
        disabled,
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Done { .. }
        }
    ));
    open(&session, &media);
    assert_eq!(
        subtitle_count(&session),
        0,
        "auto_load_external=false must prevent sidecar loading"
    );

    // 2. Re-enable auto-load, prefer Russian (`ru,rus`), set Classic style & Raised position (90).
    let configured = session.dispatch(&Command::Subtitles {
        action: SubtitleAction::UpdateSettings {
            scale: Some(1.4),
            position: Some(90),
            style: Some("Classic".to_owned()),
            default_language: Some("ru,rus".to_owned()),
            clear_default_language: false,
            auto_load_external: Some(true),
        },
    });
    assert!(matches!(
        configured,
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Done { .. }
        }
    ));
    open(&session, &media);
    assert!(
        wait_for(|| subtitle_count(&session) == 2),
        "re-enabling auto_load_external must load both sidecar tracks"
    );

    let QueryResult::SubtitleSettings { settings: view } =
        session.query(&Query::SubtitleSettings {})
    else {
        panic!("expected subtitle settings view");
    };
    assert_eq!(view.style, "Classic");
    assert_eq!(view.position, 90);
    assert_eq!(view.scale, 1.4);
    assert_eq!(view.default_language.as_deref(), Some("ru,rus"));
    assert!(view.auto_load_external);
    assert!(view.can_offer_secondary);

    let primary = view
        .primary_tracks
        .iter()
        .find(|row| row.selected)
        .expect("a primary track is selected");
    assert!(
        primary.label.contains("Russian"),
        "slang=ru,rus must pick Russian sidecar, got {:?}",
        view.primary_tracks
    );
    let english = view
        .primary_tracks
        .iter()
        .find(|row| row.label.contains("English"))
        .and_then(|row| row.id)
        .expect("English sidecar present");

    // 3. Select English as secondary subtitle and confirm no primary/secondary impersonation.
    let secondary_ok = session.dispatch(&Command::Subtitles {
        action: SubtitleAction::SelectSecondary { id: Some(english) },
    });
    assert!(matches!(
        secondary_ok,
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Done { .. }
        }
    ));
    assert!(wait_for(|| {
        let QueryResult::SubtitleSettings { settings } = session.query(&Query::SubtitleSettings {})
        else {
            return false;
        };
        let checked_primary: Vec<_> = settings
            .primary_tracks
            .iter()
            .filter(|row| row.selected)
            .map(|row| row.id)
            .collect();
        let checked_secondary: Vec<_> = settings
            .secondary_tracks
            .iter()
            .filter(|row| row.selected)
            .map(|row| row.id)
            .collect();
        checked_primary == vec![primary.id] && checked_secondary == vec![Some(english)]
    }));

    // 4. Supported text search finds the Russian cue and seeks cleanly.
    let QueryResult::SubtitleSearch { search } = session.query(&Query::SubtitleSearch {
        query: "Second Russian".to_owned(),
        limit: Some(8),
    }) else {
        panic!("expected subtitle search reply");
    };
    assert!(search.available);
    assert_eq!(search.matches.len(), 1);
    assert_eq!(search.matches[0].start_seconds, 3.0);

    drop(session);
    root.close().expect("fixture directory is removed");
}

/// One replay of the line at 1.3 s, paused and with subtitles off.
#[derive(Debug)]
struct Replayed {
    /// Seen to play from before `origin`, with the temporary track.
    played: bool,
    origin: f64,
    paused_at: f64,
    /// The longest time between two looks.
    unseen: Duration,
}

fn replayed_line(session: &Session) -> Replayed {
    use okp_session::protocol::{SeekMode, SeekPrecision, SubtitleAction, SubtitleActionResult};

    accepted(session.dispatch(&Command::Seek {
        seconds: 1.3,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    }));
    let mut origin = None;
    let mut rests = Instant::now();
    assert!(
        wait_for(|| {
            let snapshot = session.snapshot();
            // Once sound has played, libmpv can put the same seek up to 0.2 s earlier.
            let position = snapshot.time_pos.filter(|p| (p - 1.3).abs() < 0.25);
            if position != origin {
                (origin, rests) = (position, Instant::now());
            }
            snapshot.status == Status::Paused
                && origin.is_some()
                && tracks(session).subtitles[0].selected
                && rests.elapsed() >= Duration::from_millis(200)
        }),
        "Could not position fixture: {:?}",
        session.snapshot()
    );
    let origin = origin.unwrap();
    let mut looked = Instant::now();
    let result = session.dispatch(&Command::Subtitles {
        action: SubtitleAction::ReplayDialogue {},
    });
    assert!(
        matches!(result, DispatchResult::Subtitles { result: SubtitleActionResult::Done {ref message, ..} } if message == "Replaying the line"),
        "{result:?}"
    );
    let mut played = false;
    let mut unseen = Duration::ZERO;
    let mut rests: Option<Instant> = None;
    let ended = wait_for(|| {
        let snapshot = session.snapshot();
        let off = tracks(session).subtitles[0].selected;
        unseen = unseen.max(looked.elapsed());
        looked = Instant::now();
        let position = snapshot.time_pos.unwrap_or_default();
        played |= snapshot.status == Status::Playing && position < origin - 0.1 && !off;
        let paused = snapshot.status == Status::Paused && off;
        if !paused {
            rests = None;
        }
        // Before the replay begins it looks the same for a moment.
        paused && rests.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(500)
    });
    assert!(
        ended,
        "Replay did not restore Off and pause: {:?}",
        session.snapshot()
    );
    let paused_at = session.snapshot().time_pos.unwrap_or_default();
    Replayed {
        played,
        origin,
        paused_at,
        unseen,
    }
}

#[test]
fn real_mpv_replays_a_line_from_off_and_pauses_again_with_subtitles_off() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-real-dialogue");
    let media = root.path().join("movie.wav");
    // Long after the line, so that a late pause is still a pause.
    write_tone(&media, 20);
    fs::write(
        root.path().join("movie.en.srt"),
        "1\n00:00:00,700 --> 00:00:01,600\nA short line\n",
    )
    .unwrap();
    let session = Session::new(&headless_config(root.path())).unwrap();
    open(&session, &media);
    assert!(wait_for(
        || subtitle_count(&session) == 1 && session.snapshot().status == Status::Paused
    ));
    accepted(session.dispatch(&Command::SelectTrack {
        kind: TrackKind::Subtitle,
        id: None,
    }));
    // The replay takes a second. A test that did not look for a while can have missed it, or have
    // kept the session from pausing in time, and tries again. Without that the player is wrong.
    let exact = (0..5).any(|_| {
        let replay = replayed_line(&session);
        let place = replay.origin - 0.05..replay.origin + 0.45;
        let right = replay.played && place.contains(&replay.paused_at);
        assert!(
            right || replay.unseen > Duration::from_millis(200),
            "{replay:?}"
        );
        right
    });
    assert!(exact, "no replay was seen in five attempts");
    drop(session);
    root.close().unwrap();
}

/// #1769: by the flag of the file, and by the title where the file has no flag.
#[test]
fn a_film_says_which_of_its_subtitles_are_forced() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-forced-subtitles");
    let cues = root.path().join("cues.srt");
    fs::write(&cues, CUE).unwrap();
    let tone = common::tone_fixture(root.path());
    common::write_tone(&tone, 2);
    let film = root.path().join("film.mkv");
    let mut ffmpeg = std::process::Command::new("ffmpeg");
    ffmpeg.args(["-v", "error", "-y", "-i"]).arg(&tone);
    ffmpeg.arg("-i").arg(&cues).args(["-map", "0:a"]);
    // Flagged; full; told by the title only; for the hard of hearing; flagged, and yet full.
    for (at, title) in ["Russian", "Full", "Signs & Songs", "SDH", "Полные"]
        .iter()
        .enumerate()
    {
        ffmpeg.args(["-map", "1:s"]);
        ffmpeg.args([format!("-metadata:s:s:{at}"), format!("title={title}")]);
        ffmpeg.args([format!("-metadata:s:s:{at}"), "language=rus".to_owned()]);
        let flag = ["default+forced", "0", "0", "0", "forced"][at];
        ffmpeg.args([format!("-disposition:s:{at}"), flag.to_owned()]);
    }
    let made = ffmpeg.args(["-c:s", "srt"]).arg(&film).output();
    let made = made.expect("this test needs ffmpeg");
    assert!(made.status.success(), "{made:?}");
    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    open(&session, &film);
    assert!(wait_for(|| subtitle_count(&session) == 5));
    let snapshot = session.snapshot();
    let tracks = snapshot.tracks.iter();
    let subtitles = tracks.filter(|track| track.kind == TrackKind::Subtitle);
    let kinds: Vec<_> = subtitles
        .map(|track| (track.forced, track.hearing_impaired))
        .collect();
    let (forced, full, deaf) = ((true, false), (false, false), (false, true));
    assert_eq!(kinds, [forced, full, forced, deaf, full]);

    // #1770: nobody asked for subtitles, and libmpv takes the ones that the film marks.
    let chosen = || {
        let snapshot = session.snapshot();
        let mut tracks = snapshot.tracks.iter();
        let own = tracks.find(|track| track.kind == TrackKind::Subtitle && track.selected);
        own.map(|track| track.id)
    };
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(chosen(), None, "no choice and no language in the settings");

    session.dispatch(&Command::Subtitles {
        action: SubtitleAction::UpdateSettings {
            scale: None,
            position: None,
            style: None,
            default_language: Some("ru,rus".to_owned()),
            clear_default_language: false,
            auto_load_external: None,
        },
    });
    let next = root.path().join("next.mkv");
    fs::copy(&film, &next).unwrap();
    open(&session, &next);
    assert!(wait_for(|| subtitle_count(&session) == 5));
    assert!(wait_for(|| chosen() == Some(2)), "the full text");
    drop(session);
    root.close().expect("fixture directory is removed");
}

#[test]
fn an_untitled_subtitle_keeps_its_file_label_in_the_menu_and_media_information() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-subtitle-label");
    let mut config = headless_config(root.path());
    config.app.platform = okp_core::app::Platform::MacOs;
    let session = Session::new(&config).unwrap();
    open(&session, &write_media_fixture(root.path()));
    let file = root.path().join("my subtitles.srt");
    fs::write(&file, CUE).unwrap();
    accepted(session.dispatch(&Command::AddSubtitle {
        path: file.to_string_lossy().into_owned(),
    }));
    assert!(wait_for(|| tracks(&session).subtitles.iter().any(|row| {
        row.selected && row.label == "my subtitles.srt · SRT · External"
    })));
    assert!(wait_for(|| {
        let QueryResult::MediaInformation {
            information: Some(sheet),
            ..
        } = session.query(&Query::MediaInformation {
            app_build: "test".into(),
            platform: "macOS / libmpv".into(),
        })
        else {
            return false;
        };
        sheet
            .track_groups
            .iter()
            .flat_map(|group| &group.tracks)
            .any(|row| row.selected && row.title == "my subtitles.srt")
            && !sheet.clipboard_text.contains("okp-sub:")
    }));
}

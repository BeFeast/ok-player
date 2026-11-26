use super::*;
use crate::protocol::{QueryResult, TrackKind};
use crate::subtitles::{
    SubtitleAction, SubtitleActionResult, SubtitleCueStep, SubtitleSettingsView,
};
use okp_core::settings_store::SettingsStore;
use okp_test_fixtures::unique_temp_dir;
use std::fs;

fn sub_settings(session: &Session) -> SubtitleSettingsView {
    match session.query(&Query::SubtitleSettings {}) {
        QueryResult::SubtitleSettings { settings } => settings,
        other => panic!("subtitle_settings answered {other:?}"),
    }
}

fn mpv_sub(
    id: i64,
    lang: &str,
    codec: &str,
    external: bool,
    filename: Option<&str>,
    selected: bool,
) -> okp_mpv::Track {
    okp_mpv::Track {
        id,
        kind: okp_mpv::TrackKind::Subtitle,
        selected,
        external,
        external_filename: filename.map(str::to_owned),
        default: id == 1,
        title: None,
        lang: Some(lang.to_owned()),
        codec: Some(codec.to_owned()),
        audio_channels: None,
    }
}

fn session_with_profile(dir: &Path) -> (Session, Arc<FakeState>) {
    let handle = Arc::new(FakeState::default());
    lock(&handle.observation).playback.volume = Some(100.0);
    let engine = Box::new(FakeEngine(Arc::clone(&handle)));
    let settings = SettingsStore::open_at(dir.join("settings.json"));
    let history = SessionHistory::open(&dir.join("data"));
    let session = Session::start(engine, history, Some(settings));
    (session, handle)
}

fn load_file(session: &Session, handle: &Arc<FakeState>, path: &str, tracks: Vec<okp_mpv::Track>) {
    assert!(matches!(
        session.dispatch(&open(path)),
        DispatchResult::Accepted { .. }
    ));
    handle.publish(
        |obs| {
            obs.tracks = tracks;
            obs.playback.duration = Some(60.0);
            obs.playback.time_pos = Some(1.5);
            obs.subtitle_scale = Some(1.0);
            obs.secondary_subtitle_id = None;
        },
        vec![MpvEvent::FileLoaded {
            video_dimensions: None,
        }],
    );
    assert!(wait_for(|| {
        session.snapshot().status == Status::Playing
            && session
                .snapshot()
                .source
                .as_ref()
                .map(|s| s.location.as_str())
                == Some(path)
    }));
}

#[test]
fn primary_and_secondary_subtitles_never_impersonate_each_other() {
    let dir = unique_temp_dir("okp-session-subtitle-selection");
    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        "/media/dual.mkv",
        vec![
            mpv_sub(1, "eng", "subrip", false, None, true),
            mpv_sub(2, "rus", "subrip", false, None, false),
        ],
    );

    let initial = sub_settings(&session);
    assert!(initial.can_offer_secondary);
    assert_eq!(initial.primary_tracks.len(), 3); // Off + 1 + 2
    assert!(initial.primary_tracks[1].selected);
    assert!(!initial.primary_tracks[2].selected);
    assert!(initial.secondary_tracks[0].selected); // Off
    assert!(initial.secondary_tracks[1].is_primary);
    assert!(!initial.secondary_tracks[2].is_primary);

    // Selecting the active primary track as secondary must be rejected.
    let refused = session.dispatch(&Command::Subtitles {
        action: SubtitleAction::SelectSecondary { id: Some(1) },
    });
    assert!(matches!(
        refused,
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Unavailable { .. }
        }
    ));

    // Selecting track 2 as secondary succeeds; even when mpv flags BOTH tracks as `selected=true`,
    // primary tracks MUST exclude track 2 and secondary tracks MUST select only track 2.
    let ok = session.dispatch(&Command::Subtitles {
        action: SubtitleAction::SelectSecondary { id: Some(2) },
    });
    assert!(matches!(
        ok,
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Done { .. }
        }
    ));
    handle.publish(
        |obs| {
            obs.tracks = vec![
                mpv_sub(1, "eng", "subrip", false, None, true),
                mpv_sub(2, "rus", "subrip", false, None, true),
            ];
            obs.secondary_subtitle_id = Some(2);
        },
        Vec::new(),
    );
    assert!(wait_for(|| {
        let view = sub_settings(&session);
        view.secondary_tracks
            .iter()
            .any(|row| row.id == Some(2) && row.selected)
    }));

    let dual = sub_settings(&session);
    let checked_primary: Vec<_> = dual
        .primary_tracks
        .iter()
        .filter(|row| row.selected)
        .map(|row| row.id)
        .collect();
    let checked_secondary: Vec<_> = dual
        .secondary_tracks
        .iter()
        .filter(|row| row.selected)
        .map(|row| row.id)
        .collect();
    assert_eq!(checked_primary, vec![Some(1)]);
    assert_eq!(checked_secondary, vec![Some(2)]);

    // TracksView must also exclude track 2 from primary selection.
    let QueryResult::Tracks {
        tracks: tracks_view,
    } = session.query(&Query::Tracks {})
    else {
        panic!("expected tracks view");
    };
    let tracks_checked: Vec<_> = tracks_view
        .subtitles
        .iter()
        .filter(|row| row.selected)
        .map(|row| row.id)
        .collect();
    assert_eq!(tracks_checked, vec![Some(1)]);

    // Promoting track 2 to primary must clear secondary so it is never in both slots.
    assert!(matches!(
        session.dispatch(&Command::SelectTrack {
            kind: TrackKind::Subtitle,
            id: Some(2),
        }),
        DispatchResult::Accepted { .. }
    ));
    assert_eq!(
        lock(&handle.secondary_subtitles).last().copied(),
        Some(None)
    );

    // Selecting a stale/nonexistent track ID as secondary is rejected.
    let stale = session.dispatch(&Command::Subtitles {
        action: SubtitleAction::SelectSecondary { id: Some(99) },
    });
    assert!(matches!(
        stale,
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Unavailable { .. }
        }
    ));
}

#[test]
fn subtitle_settings_persist_across_relaunch_and_keep_per_file_memory_distinct() {
    let dir = unique_temp_dir("okp-session-subtitle-settings");
    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        "/media/file-a.mkv",
        vec![
            mpv_sub(1, "eng", "subrip", false, None, true),
            mpv_sub(2, "rus", "subrip", false, None, false),
        ],
    );

    // Update global defaults in Settings -> Subtitles.
    let updated = session.dispatch(&Command::Subtitles {
        action: SubtitleAction::UpdateSettings {
            scale: Some(1.4),
            position: Some(90),
            style: Some("Classic".to_owned()),
            default_language: Some("ru,rus".to_owned()),
            clear_default_language: false,
            auto_load_external: Some(false),
        },
    });
    assert!(matches!(
        updated,
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Done { .. }
        }
    ));
    assert_eq!(lock(&handle.subtitle_positions).last().copied(), Some(90.0));
    assert_eq!(
        lock(&handle.subtitle_languages).last().map(String::as_str),
        Some("ru,rus")
    );
    assert_eq!(
        lock(&handle.subtitle_autoloads).last().copied(),
        Some(false)
    );
    assert!(
        lock(&handle.subtitle_styles)
            .last()
            .is_some_and(|opts| opts.iter().any(|(k, v)| k == "sub-color" && v == "#FFFF00"))
    );

    // Set per-file delay, scale, and secondary track on file A.
    assert!(matches!(
        session.dispatch(&Command::SetSubtitleDelay { seconds: 0.25 }),
        DispatchResult::Accepted { .. }
    ));
    assert!(matches!(
        session.dispatch(&Command::SetSubtitleScale { scale: 0.8 }),
        DispatchResult::Accepted { .. }
    ));
    assert!(matches!(
        session.dispatch(&Command::Subtitles {
            action: SubtitleAction::SelectSecondary { id: Some(2) },
        }),
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Done { .. }
        }
    ));

    // Open file B -> global scale (1.4) applies, per-file delay resets to 0.
    load_file(
        &session,
        &handle,
        "/media/file-b.mkv",
        vec![mpv_sub(1, "eng", "subrip", false, None, true)],
    );
    let view_b = sub_settings(&session);
    assert_eq!(view_b.delay.label, "0 ms");
    assert_eq!(view_b.scale, 1.4);
    assert!(matches!(
        handle
            .forwarded()
            .iter()
            .rfind(|cmd| matches!(cmd, Command::SetSubtitleScale { .. })),
        Some(Command::SetSubtitleScale { scale: 1.4 })
    ));
    assert_eq!(view_b.position, 90);
    assert_eq!(view_b.style, "Classic");
    assert_eq!(view_b.default_language.as_deref(), Some("ru,rus"));
    assert!(!view_b.auto_load_external);

    // Returning to file A restores its choices after applying the global defaults.
    let before_return = handle.forwarded().len();
    load_file(
        &session,
        &handle,
        "/media/file-a.mkv",
        vec![
            mpv_sub(1, "eng", "subrip", false, None, true),
            mpv_sub(2, "rus", "subrip", false, None, false),
        ],
    );
    assert!(
        handle
            .forwarded()
            .iter().skip(before_return)
            .any(|cmd| matches!(cmd, Command::SetSubtitleDelay { seconds } if (*seconds - 0.25).abs() < 1e-6)),
        "returning to file A must restore its per-file subtitle delay"
    );
    assert!(matches!(
        handle
            .forwarded()
            .iter()
            .rfind(|cmd| matches!(cmd, Command::SetSubtitleScale { .. })),
        Some(Command::SetSubtitleScale { scale: 0.8 })
    ));
    assert_eq!(sub_settings(&session).scale, 1.4);
    assert!(
        lock(&handle.secondary_subtitles)
            .iter()
            .rev()
            .take(2)
            .any(|id| *id == Some(2)),
        "returning to file A must restore its secondary subtitle track"
    );

    // Relaunch with the same profile directory -> persisted defaults apply on startup.
    drop(session);
    let (relaunched, handle2) = session_with_profile(dir.path());
    let view = sub_settings(&relaunched);
    assert_eq!(view.scale, 1.4);
    assert_eq!(view.position, 90);
    assert_eq!(view.style, "Classic");
    assert_eq!(view.default_language.as_deref(), Some("ru,rus"));
    assert!(!view.auto_load_external);
    assert_eq!(
        lock(&handle2.subtitle_positions).first().copied(),
        Some(90.0)
    );
    assert_eq!(
        lock(&handle2.subtitle_languages)
            .first()
            .map(String::as_str),
        Some("ru,rus")
    );
    assert_eq!(
        lock(&handle2.subtitle_autoloads).first().copied(),
        Some(false)
    );
}

#[test]
fn cue_navigation_text_search_and_reserved_providers_enforce_capabilities() {
    let dir = unique_temp_dir("okp-session-subtitle-cues");
    let srt_path = dir.path().join("demo.en.srt");
    let ass_path = dir.path().join("demo.ass");
    fs::write(
        &srt_path,
        "1\n00:00:01,000 --> 00:00:03,000\nAlpha opening line\n\n\
         2\n00:00:05,000 --> 00:00:07,000\nBravo target cue\n\n\
         3\n00:00:10,000 --> 00:00:12,000\nCharlie final line\n",
    )
    .unwrap();
    fs::write(&ass_path, "[Script Info]\nTitle: Demo\n").unwrap();

    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        dir.path().join("demo.mp4").to_str().unwrap(),
        vec![
            mpv_sub(1, "en", "subrip", true, srt_path.to_str(), true),
            mpv_sub(2, "ja", "ass", true, ass_path.to_str(), false),
            mpv_sub(3, "eng", "subrip", false, None, false),
        ],
    );

    // 1. Supported external SRT: searchable, preset applies, cue step seeks accurately with delay.
    let view = sub_settings(&session);
    assert!(view.search.available);
    assert!(view.preset_applies);
    assert!(view.can_step_cue);
    assert!(!view.scribe.available);
    assert_eq!(view.scribe.badge, "SOON");
    assert!(!view.online_search.available);
    assert_eq!(view.online_search.badge, "SOON");

    let QueryResult::SubtitleSearch { search } = session.query(&Query::SubtitleSearch {
        query: "bravo".to_owned(),
        limit: Some(8),
    }) else {
        panic!("expected subtitle search result");
    };
    assert!(search.available);
    assert_eq!(search.matches.len(), 1);
    assert_eq!(search.matches[0].start_seconds, 5.0);
    assert_eq!(search.matches[0].text, "Bravo target cue");
    let match_context = search.matches[0].context;

    // Set +500ms delay -> SeekToCue(5.0) seeks to 5.5s.
    assert!(matches!(
        session.dispatch(&Command::SetSubtitleDelay { seconds: 0.5 }),
        DispatchResult::Accepted { .. }
    ));
    assert!(matches!(
        session.dispatch(&Command::Subtitles {
            action: SubtitleAction::SeekToCue {
                start_seconds: 5.0,
                context: match_context,
            },
        }),
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Done { .. }
        }
    ));
    assert!(
        handle
            .forwarded()
            .iter()
            .rev()
            .any(|cmd| matches!(cmd, Command::Seek { seconds, mode: SeekMode::Absolute, .. } if (*seconds - 5.5).abs() < 1e-6))
    );

    // StepCue Next from 1.5s (with +0.5s delay => cue_pos 1.0s) jumps to cue 2 at 5.0 + 0.5 = 5.5s.
    assert!(matches!(
        session.dispatch(&Command::Subtitles {
            action: SubtitleAction::StepCue {
                direction: SubtitleCueStep::Next
            },
        }),
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Done { .. }
        }
    ));

    // 2. Unsupported external ASS: search unavailable with honest reason, preset_applies = false.
    handle.publish(
        |obs| {
            obs.tracks = vec![
                mpv_sub(1, "en", "subrip", true, srt_path.to_str(), false),
                mpv_sub(2, "ja", "ass", true, ass_path.to_str(), true),
                mpv_sub(3, "eng", "subrip", false, None, false),
            ];
        },
        Vec::new(),
    );
    assert!(wait_for(|| !sub_settings(&session).preset_applies));
    let ass_view = sub_settings(&session);
    assert!(!ass_view.search.available);
    assert_eq!(ass_view.search.reason, "unsupported_format");
    assert!(ass_view.preset_hint.contains("authored native styling"));
    let forwarded_before_stale_seek = handle.forwarded().len();
    assert!(matches!(
        session.dispatch(&Command::Subtitles {
            action: SubtitleAction::SeekToCue {
                start_seconds: 5.0,
                context: match_context,
            },
        }),
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Unavailable { .. }
        }
    ));
    assert_eq!(handle.forwarded().len(), forwarded_before_stale_seek);

    // 3. Embedded track: search reports not_external, StepCue delegates to engine sub-seek.
    handle.publish(
        |obs| {
            obs.tracks = vec![mpv_sub(3, "eng", "subrip", false, None, true)];
        },
        Vec::new(),
    );
    assert!(wait_for(
        || sub_settings(&session).search.reason == "not_external"
    ));
    assert!(matches!(
        session.dispatch(&Command::Subtitles {
            action: SubtitleAction::StepCue {
                direction: SubtitleCueStep::Next
            },
        }),
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Done { .. }
        }
    ));
    assert_eq!(lock(&handle.subtitle_cue_steps).as_slice(), &[1]);

    // 4. Attempting reserved providers always returns Unavailable without network activity.
    assert!(matches!(
        session.dispatch(&Command::Subtitles {
            action: SubtitleAction::AttemptScribe {},
        }),
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Unavailable { .. }
        }
    ));
    assert!(matches!(
        session.dispatch(&Command::Subtitles {
            action: SubtitleAction::AttemptOnlineSearch {},
        }),
        DispatchResult::Subtitles {
            result: SubtitleActionResult::Unavailable { .. }
        }
    ));
}

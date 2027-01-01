use super::*;
use crate::protocol::{QueryResult, TrackKind};
use crate::subtitles::{
    SubtitleAction, SubtitleActionResult, SubtitleCueMatchView, SubtitleCueStep,
    SubtitleSettingsView,
};
use okp_core::settings_store::SettingsStore;
use okp_test_fixtures::unique_temp_dir;
use std::fs;

#[test]
fn jellyfin_preloads_are_scoped_to_the_playing_edition_and_do_not_change_selection() {
    let dir = unique_temp_dir("okp-session-preload");
    let (session, fake) = session_with_profile(dir.path());
    let file = tempfile::Builder::new().suffix(".srt").tempfile().unwrap();
    let path = file.path().to_str().unwrap();
    let give_at = |generation, language: &str, kept, location: Option<&str>| {
        session.dispatch(&Command::Subtitles {
            action: SubtitleAction::PreloadJellyfin {
                path: path.to_owned(),
                language: language.to_owned(),
                name: Some("English · SDH".to_owned()),
                source_generation: generation,
                kept,
                location: location.map(str::to_owned),
            },
        })
    };
    let give = |generation, language: &str, kept| give_at(generation, language, kept, None);
    let load = |generation, language: &str| give(generation, language, false);
    let open_source = |source| {
        assert!(matches!(
            session.dispatch(&Command::Open {
                source,
                resume_from: None,
                audio_track: None,
                subtitle_track: None,
            }),
            DispatchResult::Accepted { .. }
        ));
        fake.publish(
            |observation| observation.playback.duration = Some(60.0),
            vec![MpvEvent::FileLoaded {
                video_dimensions: None,
            }],
        );
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        lock(&session.shared.state).source_generation
    };
    let local = open_source(MediaSource::local(file.path()));
    assert_eq!(load(local, "eng"), DispatchResult::NoOp {});
    let generation = open_source(MediaSource::url("okpjellyfin://first/movie.mkv"));
    assert_eq!(load(local, "eng"), DispatchResult::NoOp {});
    assert!(matches!(
        load(generation, "invalid"),
        DispatchResult::Rejected { .. }
    ));
    let before = fake.forwarded();
    assert_eq!(load(generation, "heb"), DispatchResult::Applied {});
    assert_eq!(before, fake.forwarded());
    assert!(sub_settings(&session).primary_tracks[0].selected);
    let next = open_source(MediaSource::url("okpjellyfin://second/movie.mkv"));
    assert_eq!(load(generation, "rus"), DispatchResult::NoOp {});
    // The number is that of the second film already, and the file that of the first one.
    let first = Some("okpjellyfin://first/movie.mkv");
    for kept in [false, true] {
        assert_eq!(give_at(next, "rus", kept, first), DispatchResult::NoOp {});
    }
    for enabled in [false, true] {
        session.dispatch(&Command::Subtitles {
            action: SubtitleAction::UpdateSettings {
                scale: None,
                position: None,
                style: None,
                default_language: None,
                clear_default_language: false,
                auto_load_external: Some(enabled),
            },
        });
        assert_eq!(sub_settings(&session).auto_load_external, enabled);
        if !enabled {
            assert_eq!(load(next, "rus"), DispatchResult::NoOp {});
            // What the viewer had before the film opened again comes back all the same, once.
            assert_eq!(give(generation, "rus", true), DispatchResult::NoOp {});
            let second = Some("okpjellyfin://second/movie.mkv");
            let given = give_at(next, "rus", true, second);
            assert_eq!(given, DispatchResult::Applied {});
            let track = mpv_sub(1, "rus", "subrip", true, Some(path), false);
            fake.publish(|observation| observation.tracks = vec![track], vec![]);
            assert_eq!(give(next, "rus", true), DispatchResult::Applied {});
            fake.publish(|observation| observation.tracks.clear(), vec![]);
        }
    }
    session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled: true },
    });
    assert_eq!(load(next, "rus"), DispatchResult::NoOp {});
    assert_eq!(give(next, "rus", true), DispatchResult::NoOp {});
    assert_eq!(
        *lock(&fake.preloaded_subtitles),
        ["heb", "rus"].map(|language| {
            let title = "Jellyfin · English · SDH".to_owned();
            (path.to_owned(), title, language.to_owned())
        })
    );
}

fn sub_settings(session: &Session) -> SubtitleSettingsView {
    match session.query(&Query::SubtitleSettings {}) {
        QueryResult::SubtitleSettings { settings } => settings,
        other => panic!("subtitle_settings answered {other:?}"),
    }
}

fn search_hit(session: &Session, query: &str) -> SubtitleCueMatchView {
    let QueryResult::SubtitleSearch { search } = session.query(&Query::SubtitleSearch {
        query: query.to_owned(),
        limit: None,
    }) else {
        panic!("expected subtitle search result");
    };
    assert_eq!(search.matches.len(), 1, "{}", search.status);
    search.matches.into_iter().next().unwrap()
}

fn subtitle_action(session: &Session, action: SubtitleAction) -> SubtitleActionResult {
    match session.dispatch(&Command::Subtitles { action }) {
        DispatchResult::Subtitles { result } => result,
        other => panic!("unexpected subtitle action result: {other:?}"),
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
        forced: false,
        hearing_impaired: false,
        visual_impaired: false,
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
fn sync_a_paused_line_replaces_the_pending_delay_without_seeking_and_can_be_undone() {
    let dir = unique_temp_dir("okp-session-sync-paused");
    let srt = dir.path().join("Movie.scribe.srt");
    let text = "1\n00:00:10,000 --> 00:00:11,000\nOpening\n\n\
                2\n00:01:00,000 --> 00:01:02,000\nTarget\n";
    fs::write(&srt, text).unwrap();
    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        "/media/Movie.mkv",
        vec![
            mpv_sub(1, "en", "subrip", true, srt.to_str(), true),
            mpv_sub(2, "he", "subrip", false, None, false),
        ],
    );
    let hit = search_hit(&session, "target");
    assert_eq!(hit.cue_index, 1);
    handle.publish(
        |obs| {
            obs.playback.paused = true;
            obs.playback.duration = Some(120.0);
            obs.playback.time_pos = Some(61.5);
            obs.secondary_subtitle_id = Some(2);
            obs.tracks[1].selected = true;
        },
        vec![],
    );
    assert!(matches!(
        session.dispatch(&Command::SetSubtitleDelay { seconds: -0.25 }),
        DispatchResult::Accepted { .. }
    ));
    let before = handle.forwarded().len();
    let sync = SubtitleAction::SyncCue {
        cue_index: hit.cue_index,
        context: hit.context,
    };
    let undo = SubtitleAction::UndoCueSync {
        context: hit.context,
    };
    let SubtitleActionResult::Done { settings, .. } = subtitle_action(&session, sync.clone())
    else {
        panic!("expected the paused line to be synced");
    };
    assert_eq!(settings.delay.label, "+1500 ms");
    assert_eq!(settings.delay.reported, Some(0.0));
    assert!(
        settings
            .secondary_tracks
            .iter()
            .any(|track| track.selected && track.id == Some(2))
    );
    assert_eq!(session.snapshot().status, Status::Paused);
    assert!(matches!(
        subtitle_action(&session, sync),
        SubtitleActionResult::Unchanged { .. }
    ));
    assert_eq!(
        handle.forwarded()[before..],
        [Command::SetSubtitleDelay { seconds: 1.5 }]
    );

    subtitle_action(
        &session,
        SubtitleAction::SeekToCue {
            start_seconds: hit.start_seconds,
            context: hit.context,
        },
    );
    assert_eq!(
        handle.forwarded().last(),
        Some(&Command::Seek {
            seconds: 61.5,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        })
    );
    assert!(matches!(
        subtitle_action(&session, undo.clone()),
        SubtitleActionResult::Done { .. }
    ));
    assert_eq!(sub_settings(&session).delay.value, -0.25);
    assert!(matches!(
        subtitle_action(&session, undo),
        SubtitleActionResult::Unavailable { .. }
    ));
    assert_eq!(fs::read_to_string(&srt).unwrap(), text);
}

#[test]
fn sync_uses_the_live_clock_and_rejects_stale_tracks_sources_and_results() {
    let dir = unique_temp_dir("okp-session-sync-track");
    let lrc = dir.path().join("Movie.lrc");
    fs::write(&lrc, "[00:01.00] First\n[00:04.00] Second\n").unwrap();
    let track = || mpv_sub(3, "en", "lrc", true, lrc.to_str(), true);
    let (session, handle) = session_with_profile(dir.path());
    load_file(&session, &handle, "/media/Movie.mkv", vec![track()]);
    let hit = search_hit(&session, "second");
    let sync = SubtitleAction::SyncCue {
        cue_index: hit.cue_index,
        context: hit.context,
    };
    let undo = SubtitleAction::UndoCueSync {
        context: hit.context,
    };
    let refuse = |action| {
        let before = handle.forwarded();
        assert!(matches!(
            subtitle_action(&session, action),
            SubtitleActionResult::Unavailable { .. }
        ));
        assert_eq!(handle.forwarded(), before);
    };
    // The raw pump position can change before the next coalesced UI update.
    handle.publish(|obs| obs.playback.time_pos = Some(3.25), vec![]);
    assert!(matches!(
        subtitle_action(&session, sync.clone()),
        SubtitleActionResult::Done { .. }
    ));
    assert_eq!(sub_settings(&session).delay.value, -0.75);
    assert_eq!(session.snapshot().status, Status::Playing);
    search_hit(&session, "first");
    refuse(sync.clone());
    search_hit(&session, "second");

    handle.publish(
        |obs| obs.tracks[0].external_filename = Some("replacement.srt".to_owned()),
        vec![],
    );
    refuse(sync.clone());
    refuse(undo.clone());
    handle.publish(
        |obs| {
            obs.tracks = vec![track(), mpv_sub(4, "ru", "subrip", false, None, true)];
            obs.secondary_subtitle_id = Some(3);
        },
        vec![],
    );
    // The other one begins without the delay of the first.
    assert_eq!(sub_settings(&session).delay.value, 0.0);
    refuse(sync.clone());
    refuse(undo.clone());
    load_file(&session, &handle, "/media/Other.mkv", vec![track()]);
    let next = search_hit(&session, "second");
    assert_ne!(
        next.context.source_generation,
        hit.context.source_generation
    );
    refuse(sync);
    refuse(undo);
}

#[test]
fn sync_refuses_missing_positions_and_preserves_manual_edits_and_failed_undo() {
    let dir = unique_temp_dir("okp-session-sync-errors");
    let srt = dir.path().join("Movie.srt");
    fs::write(&srt, "1\n00:00:02,000 --> 00:00:03,000\nTarget\n").unwrap();
    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        "/media/Movie.mkv",
        vec![mpv_sub(1, "en", "subrip", true, srt.to_str(), true)],
    );
    let hit = search_hit(&session, "target");
    let sync = SubtitleAction::SyncCue {
        cue_index: hit.cue_index,
        context: hit.context,
    };
    let undo = SubtitleAction::UndoCueSync {
        context: hit.context,
    };
    let before = handle.forwarded();
    for position in [None, Some(-1.0), Some(603.0)] {
        handle.publish(|obs| obs.playback.time_pos = position, vec![]);
        assert!(matches!(
            subtitle_action(&session, sync.clone()),
            SubtitleActionResult::Unavailable { .. }
        ));
    }
    assert_eq!(handle.forwarded(), before);
    handle.publish(|obs| obs.playback.time_pos = Some(3.0), vec![]);
    assert!(matches!(
        subtitle_action(&session, sync.clone()),
        SubtitleActionResult::Done { .. }
    ));
    *lock(&handle.refuse_with) = Some("delay refused".to_owned());
    assert_eq!(
        subtitle_action(&session, undo.clone()),
        SubtitleActionResult::Failed {
            message: "delay refused".to_owned(),
        }
    );
    assert_eq!(sub_settings(&session).delay.value, 1.0);
    assert!(matches!(
        subtitle_action(&session, undo.clone()),
        SubtitleActionResult::Done { .. }
    ));
    assert_eq!(sub_settings(&session).delay.value, 0.0);
    assert!(matches!(
        subtitle_action(&session, sync),
        SubtitleActionResult::Done { .. }
    ));
    session.dispatch(&Command::SetSubtitleDelay { seconds: 0.125 });
    assert!(matches!(
        subtitle_action(&session, undo),
        SubtitleActionResult::Unavailable { .. }
    ));
    assert_eq!(sub_settings(&session).delay.value, 0.125);
}

#[test]
fn sync_via_the_wire_restores_only_the_non_private_file_delay_after_restart() {
    let dir = unique_temp_dir("okp-session-sync-history");
    let srt = dir.path().join("Movie.srt");
    fs::write(&srt, "1\n00:00:02,000 --> 00:00:03,000\nTarget\n").unwrap();
    let track = || mpv_sub(7, "en", "subrip", true, srt.to_str(), true);
    let path = "/media/Movie.mkv";
    for (private, position) in [(false, 3.5), (true, 1.0)] {
        let (session, handle) = session_with_profile(dir.path());
        if private {
            session.dispatch(&Command::History {
                action: HistoryAction::SetPrivate { enabled: true },
            });
        }
        load_file(&session, &handle, path, vec![track()]);
        handle.publish(|obs| obs.playback.time_pos = Some(position), vec![]);
        let hit = search_hit(&session, "target");
        let command = serde_json::json!({
            "schema_version": 1, "command": {"subtitles": {"action": {"sync_cue": {
                "cue_index": hit.cue_index,
                "context": {"source_generation": hit.context.source_generation, "track_id": 7}
            }}}}
        });
        let reply: DispatchReply =
            serde_json::from_str(&session.dispatch_json(&command.to_string())).unwrap();
        let DispatchResult::Subtitles {
            result: SubtitleActionResult::Done { settings, .. },
        } = reply.result
        else {
            panic!("expected a successful subtitle sync");
        };
        assert_eq!(settings.delay.value, position - 2.0);
    }
    let (reopened, handle) = session_with_profile(dir.path());
    load_file(&reopened, &handle, path, vec![track()]);
    assert!(
        handle
            .forwarded()
            .contains(&Command::SetSubtitleDelay { seconds: 1.5 })
    );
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
    let secondary_before_return = lock(&handle.secondary_subtitles).len();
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
    assert_eq!(
        lock(&handle.secondary_subtitles)[secondary_before_return..].last(),
        Some(&Some(2)),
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

    // StepCue Next jumps to cue 2, which the delay shows at 5.0 + 0.5 = 5.5s.
    let before_step = handle.forwarded().len();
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
    assert_eq!(
        handle.forwarded()[before_step..],
        [Command::Seek {
            seconds: 5.5,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        }]
    );

    // 2. External ASS: it is searched by what is said, and keeps its own look.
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
    assert!(ass_view.search.available, "{}", ass_view.search.message);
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

    // A format whose text is not read: search unavailable with honest reason.
    handle.publish(
        |obs| {
            let path = Some("/media/Film.ja.vtt");
            obs.tracks = vec![mpv_sub(2, "ja", "webvtt", true, path, true)];
        },
        Vec::new(),
    );
    assert!(wait_for(
        || sub_settings(&session).search.reason == "unsupported_format"
    ));
    assert!(!sub_settings(&session).search.available);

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

fn primary_command(id: Option<i64>) -> Command {
    Command::SelectTrack {
        kind: TrackKind::Subtitle,
        id,
    }
}

/// #1880. The film comes back with only a second subtitle, which the engine refuses or never tells of.
#[test]
fn a_second_subtitle_that_does_not_come_back_gets_no_delay() {
    for refused in [true, false] {
        let dir = unique_temp_dir("okp-session-second-refused");
        let (session, handle) = session_with_profile(dir.path());
        let source = "/media/test.mkv";
        let tracks = |second| {
            vec![
                mpv_sub(1, "en", "subrip", false, None, false),
                mpv_sub(2, "he", "subrip", false, None, second),
            ]
        };
        let delay = |seconds| Command::SetSubtitleDelay { seconds };
        load_file(&session, &handle, source, tracks(false));
        let second = SubtitleAction::SelectSecondary { id: Some(2) };
        subtitle_action(&session, second);
        handle.publish(|obs| obs.tracks = tracks(true), vec![]);
        session.dispatch(&delay(1.0));
        load_file(&session, &handle, "/media/Other.mkv", vec![]);
        handle.refuse_second.store(refused, Ordering::Release);
        load_file(&session, &handle, source, tracks(false));
        {
            // Keep the event loop from refreshing the engine before we change the delay.
            let mut state = lock(&session.shared.state);
            if !refused {
                assert_eq!(state.tracks.wanted_secondary(), Some(2));
                std::thread::sleep(crate::tracks::ANSWERS + Duration::from_millis(100));
            }
            // Nothing is on, so this delay waits for the first subtitle that is chosen.
            assert!(matches!(
                state.dispatch_player(&*session.shared.engine, &delay(3.0)),
                DispatchResult::Accepted { .. }
            ));
        }
        session.dispatch(&primary_command(Some(1)));
        assert_eq!(sub_settings(&session).delay.value, 3.0, "{refused}");
        session.dispatch(&primary_command(Some(2)));
        assert_eq!(sub_settings(&session).delay.value, 1.0, "{refused}");
    }
}

#[test]
fn an_expired_secondary_request_preserves_the_delay_while_tracks_are_empty() {
    let dir = unique_temp_dir("okp-session-empty-subtitle-tracks");
    let (session, handle) = session_with_profile(dir.path());
    let tracks = || {
        vec![
            mpv_sub(1, "en", "subrip", false, None, true),
            mpv_sub(2, "he", "subrip", false, None, false),
        ]
    };
    load_file(&session, &handle, "/media/test.mkv", tracks());
    let delay = Command::SetSubtitleDelay { seconds: 1.0 };
    assert!(matches!(
        session.dispatch(&delay),
        DispatchResult::Accepted { .. }
    ));

    let mut state = lock(&session.shared.state);
    let engine = &*session.shared.engine;
    state.tracks.set_asked_secondary(Some(2));
    handle.publish(|obs| obs.tracks.clear(), vec![]);
    state.refresh(engine, Instant::now());
    assert!(state.open_subtitles().0.is_empty());
    assert_eq!(state.tracks.wanted_secondary(), Some(2));

    // The next delay check runs before an engine observation clears the expired request.
    std::thread::sleep(crate::tracks::ANSWERS + Duration::from_millis(100));
    assert!(state.tracks.secondary_request_expired());
    let before = handle.forwarded().len();
    state.follow_file_delays(engine, Instant::now());
    handle.publish(|obs| obs.tracks = tracks(), vec![]);
    state.refresh(engine, Instant::now());
    assert_eq!(&handle.forwarded()[before..], &[]);
}

/// #1880. Nothing of this waits for the engine to tell which subtitle is on.
#[test]
fn a_delay_right_after_the_choice_of_a_subtitle_is_of_that_one() {
    let dir = unique_temp_dir("okp-session-delay-at-once");
    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        "/media/test.mkv",
        vec![
            mpv_sub(1, "en", "subrip", false, None, true),
            mpv_sub(9, "he", "subrip", false, None, false),
        ],
    );
    let delay = |seconds| Command::SetSubtitleDelay { seconds };
    session.dispatch(&delay(1.0));
    session.dispatch(&primary_command(Some(9)));
    assert_eq!(handle.forwarded().last(), Some(&delay(0.0)));
    session.dispatch(&delay(2.0));
    session.dispatch(&primary_command(Some(1)));
    assert_eq!(handle.forwarded().last(), Some(&delay(1.0)));
    session.dispatch(&primary_command(Some(9)));
    assert_eq!(handle.forwarded().last(), Some(&delay(2.0)));
}

/// #1880. The viewer adds a file and moves it before the engine has read it. The one that was on until then
/// keeps its own delay, and gets the new one only when the file never comes.
#[test]
fn a_delay_right_after_a_file_was_added_is_of_that_file() {
    for on in [None, Some(1)] {
        for comes in [true, false] {
            let said = format!("on: {on:?}, comes: {comes}");
            let dir = unique_temp_dir("okp-session-delay-added");
            let path = dir.path().join("extra.srt");
            fs::write(&path, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
            let (session, handle) = session_with_profile(dir.path());
            let inside = |on: Option<i64>| mpv_sub(1, "en", "subrip", false, None, on == Some(1));
            load_file(&session, &handle, "/media/test.mkv", vec![inside(on)]);
            let delay = |seconds| Command::SetSubtitleDelay { seconds };
            if on.is_some() {
                session.dispatch(&delay(1.0));
            }
            session.dispatch(&Command::AddSubtitle {
                path: path.to_string_lossy().into_owned(),
            });
            session.dispatch(&delay(0.25));
            handle.publish(|obs| obs.subtitle_delay = 0.25, vec![]);
            assert_eq!(sub_settings(&session).delay.value, 0.25, "{said}");
            if comes {
                let added = mpv_sub(2, "und", "subrip", true, path.to_str(), true);
                handle.publish(|obs| obs.tracks = vec![inside(None), added], vec![]);
                assert_eq!(sub_settings(&session).delay.value, 0.25, "{said}");
                session.dispatch(&primary_command(Some(1)));
                let own = if on.is_some() { 1.0 } else { 0.0 };
                assert_eq!(handle.forwarded().last(), Some(&delay(own)), "{said}");
                session.dispatch(&primary_command(Some(2)));
                assert_eq!(handle.forwarded().last(), Some(&delay(0.25)), "{said}");
            } else if on.is_some() {
                let mut state = lock(&session.shared.state);
                state.file_delays.added.as_mut().unwrap().until = Instant::now();
                drop(state);
                handle.publish(|_| {}, vec![]);
                session.dispatch(&primary_command(None));
                session.dispatch(&primary_command(Some(1)));
                assert_eq!(handle.forwarded().last(), Some(&delay(0.25)), "{said}");
            }
        }
    }
}

/// #1880. The wait for an added file ends with another choice, with another film, and as soon as the engine
/// refuses the file. It is told of the last file only.
#[test]
fn the_wait_for_an_added_file_ends_with_what_comes_between() {
    let delay = |seconds| Command::SetSubtitleDelay { seconds };
    for case in [
        "picks",
        "off",
        "another film",
        "closed",
        "refused",
        "first refused",
    ] {
        let dir = unique_temp_dir("okp-session-delay-between");
        let file = |name: &str| {
            let path = dir.path().join(name);
            fs::write(&path, format!("1\n00:00:01,000 --> 00:00:02,000\n{name}\n")).unwrap();
            path.to_string_lossy().into_owned()
        };
        let (extra, last) = (file("extra.srt"), file("last.srt"));
        let (session, handle) = session_with_profile(dir.path());
        let inside = |on| {
            vec![
                mpv_sub(1, "en", "subrip", false, None, on == 1),
                mpv_sub(2, "he", "subrip", false, None, on == 2),
            ]
        };
        load_file(&session, &handle, "/media/test.mkv", inside(1));
        session.dispatch(&delay(1.0));
        let add = |path: &String| {
            let reply = session.dispatch(&Command::AddSubtitle { path: path.clone() });
            let DispatchResult::Accepted { request_id } = reply else {
                panic!("{case}: {reply:?}");
            };
            request_id
        };
        let refuse = |request_id| {
            let error = MpvEvent::CommandReply {
                request_id,
                error: -12,
            };
            handle.publish(|_| {}, vec![error]);
            sub_settings(&session);
        };
        let request = add(&extra);
        // What the subtitle `id` gets when it comes on.
        let gives = |id: i64, seconds: f64| {
            session.dispatch(&primary_command(None));
            session.dispatch(&primary_command(Some(id)));
            assert_eq!(sub_settings(&session).delay.value, seconds, "{case}, {id}");
        };
        match case {
            "picks" => {
                session.dispatch(&primary_command(Some(2)));
                session.dispatch(&delay(0.25));
                gives(1, 1.0);
                gives(2, 0.25);
            }
            "off" => {
                session.dispatch(&primary_command(None));
                session.dispatch(&delay(0.25));
                let mut tracks = inside(0);
                tracks.push(mpv_sub(3, "und", "subrip", true, Some(&extra), false));
                handle.publish(|obs| obs.tracks = tracks, vec![]);
                gives(3, 0.0);
                // One that was moved while nothing was on waits for the next one of the film.
                gives(1, 0.25);
            }
            "another film" | "closed" => {
                if case == "closed" {
                    session.dispatch(&Command::Close {});
                }
                load_file(&session, &handle, "/media/Other.mkv", inside(1));
                session.dispatch(&delay(0.25));
                gives(2, 0.0);
                gives(1, 0.25);
                assert!(lock(&session.shared.state).file_delays.added.is_none());
            }
            "refused" => {
                session.dispatch(&delay(0.25));
                refuse(request);
                gives(2, 0.0);
                gives(1, 0.25);
            }
            _ => {
                session.dispatch(&delay(0.5));
                add(&last);
                session.dispatch(&delay(0.25));
                refuse(request);
                let mut tracks = inside(0);
                tracks.push(mpv_sub(3, "und", "subrip", true, Some(&last), true));
                handle.publish(|obs| obs.tracks = tracks, vec![]);
                assert_eq!(sub_settings(&session).delay.value, 0.25, "{case}");
                gives(1, 1.0);
                gives(3, 0.25);
            }
        }
    }
}

/// The video has gone over to its copy, which waits for an added file. The delay from before the handoff comes
/// back with that file, and the viewer has moved it meanwhile.
#[test]
fn a_delay_that_is_moved_during_a_handoff_is_not_put_back() {
    use crate::local_handoff::PendingHandoffSubtitles;
    use okp_core::replay_handoff::SelectedTrackIntent;

    let dir = unique_temp_dir("okp-session-delay-handoff");
    let path = dir.path().join("extra.srt");
    fs::write(&path, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
    let (session, handle) = session_with_profile(dir.path());
    let file = |on| vec![mpv_sub(1, "und", "subrip", true, path.to_str(), on)];
    load_file(&session, &handle, "/media/test.mkv", file(true));
    let delay = |seconds| Command::SetSubtitleDelay { seconds };
    session.dispatch(&delay(0.25));
    handle.publish(|obs| obs.subtitle_delay = 0.25, vec![]);
    lock(&session.shared.state).pending_handoff_subtitles = Some(PendingHandoffSubtitles {
        expected_external_paths: vec![path.to_string_lossy().into_owned()],
        subtitle_intent: SelectedTrackIntent::Off,
        secondary_subtitle_intent: SelectedTrackIntent::Off,
        subtitle_delay: 0.25,
        strict: false,
        deadline: Instant::now() + Duration::from_secs(5),
    });
    session.dispatch(&delay(1.25));
    handle.publish(
        |obs| {
            obs.subtitle_delay = 1.25;
            obs.tracks = file(true);
        },
        vec![],
    );
    assert!(wait_for(|| {
        lock(&session.shared.state)
            .pending_handoff_subtitles
            .is_none()
    }));
    let mut delays = handle.forwarded();
    delays.retain(|it| matches!(it, Command::SetSubtitleDelay { .. }));
    assert_eq!(delays.last(), Some(&delay(1.25)));
}

/// The files of the handoff are there while the engine has not answered for one that the viewer added. The
/// handoff waits for that answer: after a refusal it still gives back what was on.
#[test]
fn a_file_that_is_refused_late_during_a_handoff_gives_back_what_was_on() {
    use crate::local_handoff::PendingHandoffSubtitles;
    use okp_core::replay_handoff::{SelectedTrackIntent, TrackDescriptor};

    let dir = unique_temp_dir("okp-session-late-refusal");
    let path = dir.path().join("extra.srt");
    fs::write(&path, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
    let (session, handle) = session_with_profile(dir.path());
    let tracks = |with_file: bool| {
        let mut tracks = vec![
            mpv_sub(1, "en", "subrip", false, None, false),
            mpv_sub(2, "he", "subrip", false, None, true),
        ];
        if with_file {
            tracks.push(mpv_sub(3, "und", "subrip", true, path.to_str(), false));
        }
        tracks
    };
    load_file(&session, &handle, "/media/test.mkv", tracks(false));
    let handoff = || PendingHandoffSubtitles {
        expected_external_paths: vec![path.to_string_lossy().into_owned()],
        subtitle_intent: SelectedTrackIntent::Match(TrackDescriptor {
            id: 1,
            external: false,
            external_filename: None,
            default: false,
            title: None,
            lang: Some("en".to_owned()),
            codec: None,
        }),
        secondary_subtitle_intent: SelectedTrackIntent::Off,
        subtitle_delay: 0.0,
        strict: false,
        deadline: Instant::now() + Duration::from_secs(30),
    };
    lock(&session.shared.state).handoff_waits_for(Some(handoff()));
    let ids = ["/media/one.srt", "/media/two.srt"].map(|path| {
        let path = path.to_owned();
        let reply = session.dispatch(&Command::AddSubtitle { path });
        let DispatchResult::Accepted { request_id } = reply else {
            panic!("{reply:?}");
        };
        request_id
    });
    let refused = |request_id| MpvEvent::CommandReply {
        request_id,
        error: -12,
    };
    handle.publish(|obs| obs.tracks = tracks(true), vec![refused(ids[0])]);
    handle.publish(|obs| obs.playback.volume = Some(42.0), vec![]);
    assert!(wait_for(|| session.snapshot().volume == Some(42.0)));
    let waits = || {
        lock(&session.shared.state)
            .pending_handoff_subtitles
            .is_some()
    };
    assert!(waits(), "one file has no answer yet");
    handle.publish(|_| {}, vec![refused(ids[1])]);
    assert!(wait_for(|| !waits()));
    let mut choices = handle.forwarded();
    choices.retain(|it| *it == primary_command(Some(1)));
    assert_eq!(choices.len(), 1, "{:?}", handle.forwarded());

    // The next handoff does not wait for a file of this one, which never gets its answer.
    lock(&session.shared.state).handoff_waits_for(Some(handoff()));
    let path = "/media/three.srt".to_owned();
    session.dispatch(&Command::AddSubtitle { path });
    lock(&session.shared.state).handoff_waits_for(Some(handoff()));
    handle.publish(|obs| obs.playback.volume = Some(43.0), vec![]);
    assert!(wait_for(|| session.snapshot().volume == Some(43.0)));
    assert!(!waits(), "the file is of the handoff before");
}

/// The handoff has failed, and the stream waits for its files. What the viewer did during the change is sent
/// again, and what comes back with the files does not undo it.
#[test]
fn what_was_done_during_a_failed_handoff_is_not_undone_by_the_files_of_the_stream() {
    use crate::local_handoff::{PendingHandoffSubtitles, PendingSwitchAction};
    use okp_core::replay_handoff::{SelectedTrackIntent, TrackDescriptor};

    for case in [
        "off",
        "file",
        "second off",
        "delay",
        "second first",
        "second refused",
    ] {
        let dir = unique_temp_dir("okp-session-failed-handoff");
        let path = dir.path().join("extra.srt");
        fs::write(&path, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
        let (session, handle) = session_with_profile(dir.path());
        let tracks = |with_files: bool| {
            let first_on = !(with_files && matches!(case, "off" | "file"));
            let mut tracks = vec![
                mpv_sub(1, "en", "subrip", false, None, first_on),
                mpv_sub(2, "he", "subrip", false, None, false),
            ];
            if with_files {
                tracks.push(mpv_sub(3, "und", "subrip", true, path.to_str(), false));
                let added = Some("/media/added.srt");
                tracks.push(mpv_sub(4, "und", "subrip", true, added, case == "file"));
            }
            tracks
        };
        load_file(&session, &handle, "/media/test.mkv", tracks(false));
        // The delay of the one that is on. The viewer moves it on during the change, and it is sent again below.
        let delay = |seconds| Command::SetSubtitleDelay { seconds };
        let moved = if case == "delay" { 1.25 } else { 0.25 };
        session.dispatch(&delay(0.25));
        session.dispatch(&delay(moved));
        handle.publish(|obs| obs.subtitle_delay = moved, vec![]);
        let of = |id, lang: &str| {
            SelectedTrackIntent::Match(TrackDescriptor {
                id,
                external: false,
                external_filename: None,
                default: false,
                title: None,
                lang: Some(lang.to_owned()),
                codec: None,
            })
        };
        let request_id = 9_000;
        let first = |id| PendingSwitchAction::SelectTrack {
            kind: TrackKind::Subtitle,
            id,
            request_id,
        };
        let actions = match case {
            "off" => vec![first(None)],
            // The second one was the first for a moment, and the second place is empty since.
            "second first" => vec![first(Some(2)), first(Some(1))],
            "second refused" => vec![],
            "file" => vec![PendingSwitchAction::AddSubtitle {
                path: "/media/added.srt".to_owned(),
                request_id,
            }],
            "second off" => vec![PendingSwitchAction::SelectSecondarySubtitle {
                id: None,
                request_id,
            }],
            _ => vec![PendingSwitchAction::SetSubtitleDelay {
                seconds: 1.25,
                request_id,
            }],
        };
        {
            let mut state = lock(&session.shared.state);
            state.handoff_waits_for(Some(PendingHandoffSubtitles {
                expected_external_paths: vec![path.to_string_lossy().into_owned()],
                subtitle_intent: of(1, "en"),
                secondary_subtitle_intent: of(2, "he"),
                subtitle_delay: 0.25,
                strict: false,
                deadline: Instant::now() + Duration::from_secs(30),
            }));
            let engine = &*session.shared.engine;
            state.replay_switch_actions_and_seeks(engine, 0.0, actions, Vec::new());
        }
        if case == "second refused" {
            // The engine keeps it, so it is to come back with the files too.
            handle.publish(
                |obs| {
                    obs.tracks[1].selected = true;
                    obs.secondary_subtitle_id = Some(2);
                },
                vec![],
            );
            handle.refuse_second.store(true, Ordering::Release);
            let off = SubtitleAction::SelectSecondary { id: None };
            let answer = subtitle_action(&session, off);
            assert!(
                matches!(answer, SubtitleActionResult::Failed { .. }),
                "{answer:?}"
            );
            handle.refuse_second.store(false, Ordering::Release);
        }
        let asked = handle.forwarded().len();
        let seconds = lock(&handle.secondary_subtitles).len();
        let answer = MpvEvent::CommandReply {
            request_id,
            error: 0,
        };
        handle.publish(
            |obs| {
                obs.tracks = tracks(true);
                obs.secondary_subtitle_id = None;
                obs.subtitle_delay = moved;
            },
            vec![answer],
        );
        assert!(
            wait_for(|| lock(&session.shared.state)
                .pending_handoff_subtitles
                .is_none()),
            "{case}"
        );
        let after = handle.forwarded().split_off(asked);
        assert!(
            !after.contains(&primary_command(Some(1))),
            "{case}: {after:?}"
        );
        // Another one that comes on has its own, and only the one from before the change is not to come back.
        let old = matches!(case, "off" | "file" | "delay").then(|| delay(0.25));
        assert!(
            !old.is_some_and(|old| after.contains(&old)),
            "{case}: {after:?}"
        );
        let second = lock(&handle.secondary_subtitles).split_off(seconds);
        let stays = !matches!(case, "second off" | "second first");
        assert_eq!(second.contains(&Some(2)), stays, "{case}: {second:?}");
    }
}

/// Two tracks of one language, of which the file prefers one. The second place keeps the other one when the viewer
/// turns the preferred one on.
#[test]
fn a_twin_of_the_second_subtitle_does_not_take_its_place_during_a_handoff() {
    use crate::local_handoff::PendingHandoffSubtitles;
    use okp_core::replay_handoff::SelectedTrackIntent;

    // With another number: the copy counts its tracks in its own way.
    for (chosen, number, stays) in [(2, 3, true), (3, 3, false), (2, 7, true)] {
        let dir = unique_temp_dir("okp-session-twin-handoff");
        let (session, handle) = session_with_profile(dir.path());
        let mut tracks = vec![
            mpv_sub(1, "en", "subrip", false, None, true),
            mpv_sub(2, "he", "subrip", false, None, false),
            mpv_sub(3, "he", "subrip", false, None, false),
        ];
        tracks[1].default = true;
        load_file(&session, &handle, "/media/test.mkv", tracks);
        let kept = {
            let mut state = lock(&session.shared.state);
            let intent = |id| state.tracks.subtitle_intent(Some(id));
            let (first, mut second) = (intent(1), intent(3));
            if let SelectedTrackIntent::Match(track) = &mut second {
                track.id = number;
            }
            state.handoff_waits_for(Some(PendingHandoffSubtitles {
                expected_external_paths: vec!["/media/late.srt".to_owned()],
                subtitle_intent: first,
                secondary_subtitle_intent: second.clone(),
                subtitle_delay: 0.0,
                strict: false,
                deadline: Instant::now() + Duration::from_secs(30),
            }));
            second
        };
        session.dispatch(&primary_command(Some(chosen)));
        let state = lock(&session.shared.state);
        let files = state.pending_handoff_subtitles.as_ref().unwrap();
        let expected = if stays {
            kept
        } else {
            SelectedTrackIntent::Off
        };
        assert_eq!(
            files.secondary_subtitle_intent, expected,
            "{chosen} {number}"
        );
    }
}

/// Without files to wait for: the engine has the second subtitle, which the viewer made the first one meanwhile.
#[test]
fn a_second_subtitle_that_became_the_first_during_a_handoff_is_not_both() {
    use crate::local_handoff::PendingSwitchAction;

    let dir = unique_temp_dir("okp-session-second-first");
    let (session, handle) = session_with_profile(dir.path());
    let tracks = vec![
        mpv_sub(1, "en", "subrip", false, None, true),
        mpv_sub(2, "he", "subrip", false, None, false),
    ];
    load_file(&session, &handle, "/media/test.mkv", tracks);
    subtitle_action(&session, SubtitleAction::SelectSecondary { id: Some(2) });
    let action = PendingSwitchAction::SelectTrack {
        kind: TrackKind::Subtitle,
        id: Some(2),
        request_id: 9_000,
    };
    let engine = &*session.shared.engine;
    lock(&session.shared.state).replay_switch_actions_and_seeks(
        engine,
        0.0,
        vec![action],
        Vec::new(),
    );
    assert_eq!(lock(&handle.secondary_subtitles).last(), Some(&None));
    assert_eq!(handle.forwarded().last(), Some(&primary_command(Some(2))));
    let wanted = lock(&session.shared.state).tracks.wanted_secondary();
    assert_eq!(
        wanted, None,
        "the next choice knows that the place is empty"
    );
}

/// The same, and the engine refuses the first one: the second subtitle comes back.
#[test]
fn a_second_subtitle_stays_when_it_cannot_become_the_first_during_a_handoff() {
    use crate::local_handoff::PendingSwitchAction;

    struct Refuses(FakeEngine);
    impl Engine for Refuses {
        fn forward(&self, command: &Command, request_id: u64) -> Result<Option<i64>, String> {
            if matches!(command, Command::SelectTrack { .. }) {
                return Err("no first subtitle".to_owned());
            }
            self.0.forward(command, request_id)
        }
        fn select_secondary_subtitle(&self, id: Option<i64>) -> Result<(), String> {
            self.0.select_secondary_subtitle(id)
        }
        fn subtitles_and_delay_now(&self) -> Option<([Option<i64>; 2], f64)> {
            self.0.subtitles_and_delay_now()
        }
        fn observe(&self) -> Observation {
            self.0.observe()
        }
        fn take_events(&self) -> Vec<EntryEvent> {
            self.0.take_events()
        }
        fn set_listener(&self, listener: Option<ChangeListener>) {
            self.0.set_listener(listener);
        }
    }

    let dir = unique_temp_dir("okp-session-second-stays");
    let (session, handle) = session_with_profile(dir.path());
    let tracks = vec![
        mpv_sub(1, "en", "subrip", false, None, true),
        mpv_sub(2, "he", "subrip", false, None, false),
    ];
    load_file(&session, &handle, "/media/test.mkv", tracks);
    subtitle_action(&session, SubtitleAction::SelectSecondary { id: Some(2) });
    let action = PendingSwitchAction::SelectTrack {
        kind: TrackKind::Subtitle,
        id: Some(2),
        request_id: 9_000,
    };
    let engine = Refuses(FakeEngine(Arc::clone(&handle)));
    let mut state = lock(&session.shared.state);
    state.replay_switch_actions_and_seeks(&engine, 0.0, vec![action], Vec::new());
    assert_eq!(*lock(&handle.secondary_subtitles), [Some(2), None, Some(2)]);
    assert_eq!(state.tracks.wanted_secondary(), Some(2));
}

/// The same with a choice: the subtitle from before the handoff does not come on again over it.
#[test]
fn a_subtitle_that_is_chosen_during_a_handoff_is_not_put_back() {
    use crate::local_handoff::PendingHandoffSubtitles;
    use okp_core::replay_handoff::{SelectedTrackIntent, TrackDescriptor};

    for case in [
        "nothing",
        "off",
        "another",
        "second",
        "second off",
        "refused",
        "refused after off",
    ] {
        let dir = unique_temp_dir("okp-session-choice-handoff");
        let path = dir.path().join("extra.srt");
        fs::write(&path, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
        let (session, handle) = session_with_profile(dir.path());
        let tracks = |on: Option<i64>, with_file: bool| {
            let mut tracks = vec![
                mpv_sub(1, "en", "subrip", false, None, on == Some(1)),
                mpv_sub(2, "he", "subrip", false, None, on == Some(2)),
                mpv_sub(3, "ru", "subrip", false, None, on == Some(3)),
            ];
            if with_file {
                tracks.push(mpv_sub(4, "und", "subrip", true, path.to_str(), false));
            }
            tracks
        };
        load_file(&session, &handle, "/media/test.mkv", tracks(Some(1), false));
        let of = |id, lang: &str| {
            SelectedTrackIntent::Match(TrackDescriptor {
                id,
                external: false,
                external_filename: None,
                default: false,
                title: None,
                lang: Some(lang.to_owned()),
                codec: None,
            })
        };
        lock(&session.shared.state).pending_handoff_subtitles = Some(PendingHandoffSubtitles {
            expected_external_paths: vec![path.to_string_lossy().into_owned()],
            subtitle_intent: of(1, "en"),
            secondary_subtitle_intent: of(3, "ru"),
            subtitle_delay: 0.0,
            strict: false,
            deadline: Instant::now() + Duration::from_secs(5),
        });
        let second = |id| {
            subtitle_action(&session, SubtitleAction::SelectSecondary { id });
        };
        let (mut first_on, mut second_on) = (Some(1), Some(3));
        match case {
            "off" | "refused after off" => first_on = None,
            "another" => first_on = Some(2),
            "second" => second_on = Some(2),
            "second off" => second_on = None,
            _ => {}
        }
        // A file that the engine refuses changes nothing of what comes back.
        let refused = case.starts_with("refused").then(|| {
            let path = "/media/refused.srt".to_owned();
            let reply = session.dispatch(&Command::AddSubtitle { path });
            let DispatchResult::Accepted { request_id } = reply else {
                panic!("{case}: {reply:?}");
            };
            request_id
        });
        if first_on != Some(1) {
            session.dispatch(&primary_command(first_on));
        }
        if let Some(request_id) = refused {
            let error = MpvEvent::CommandReply {
                request_id,
                error: -12,
            };
            handle.publish(|_| {}, vec![error]);
            assert!(wait_for(|| lock(&session.shared.state)
                .handoff_files
                .is_empty()));
            let state = lock(&session.shared.state);
            let files = state.pending_handoff_subtitles.as_ref().unwrap();
            let expected = if first_on.is_none() {
                SelectedTrackIntent::Off
            } else {
                of(1, "en")
            };
            assert_eq!(files.subtitle_intent, expected, "{case}");
        }
        if second_on != Some(3) {
            // The engine has the second one of before by now.
            handle.publish(|obs| obs.secondary_subtitle_id = Some(3), vec![]);
            second(second_on);
        }
        let asked = handle.forwarded().len();
        let seconds = lock(&handle.secondary_subtitles).len();
        handle.publish(
            |obs| {
                obs.tracks = tracks(first_on, true);
                obs.secondary_subtitle_id = if second_on == Some(3) {
                    None
                } else {
                    second_on
                };
            },
            vec![],
        );
        assert!(wait_for(|| {
            lock(&session.shared.state)
                .pending_handoff_subtitles
                .is_none()
        }));
        let mut picks = handle.forwarded().split_off(asked);
        picks.retain(|it| matches!(it, Command::SelectTrack { .. }));
        assert_eq!(picks, [], "{case}: the first one is on as it is");
        let put_back = lock(&handle.secondary_subtitles).split_off(seconds);
        let expected: &[_] = if second_on == Some(3) {
            &[Some(3)]
        } else {
            &[]
        };
        assert_eq!(put_back, expected, "{case}: the second one");
    }
}

#[test]
fn replay_from_off_keeps_the_last_language_and_uses_the_rendered_line_time() {
    let dir = unique_temp_dir("okp-session-replay-off");
    let path = dir.path().join("movie.he.srt");
    let contents = "1\n00:00:15,000 --> 00:00:17,500\nשלום\n";
    fs::write(&path, contents).unwrap();
    let (session, handle) = session_with_profile(dir.path());
    let source = "/media/test.mkv";
    load_file(
        &session,
        &handle,
        source,
        vec![
            mpv_sub(1, "en", "subrip", false, None, false),
            mpv_sub(9, "he", "subrip", true, path.to_str(), true),
        ],
    );
    let delay = |seconds| Command::SetSubtitleDelay { seconds };
    session.dispatch(&delay(1.0));
    handle.publish(|obs| obs.subtitle_delay = 1.0, vec![]);
    session.dispatch(&primary_command(None));
    assert_eq!(handle.forwarded().last(), Some(&delay(0.0)));
    handle.publish(
        |obs| {
            obs.tracks[1].selected = false;
            obs.playback.time_pos = Some(17.0);
            obs.subtitle_delay = 0.0;
        },
        vec![],
    );
    let before = handle.forwarded().len();
    assert!(matches!(
        subtitle_action(&session, SubtitleAction::ReplayDialogue {}),
        SubtitleActionResult::Done { .. }
    ));
    let expected_seek = Command::Seek {
        seconds: 15.65,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    };
    assert_eq!(
        &handle.forwarded()[before..],
        &[primary_command(Some(9)), expected_seek]
    );
    // Don't complete on the old clock or when passing the original position mid-line.
    handle.publish(
        |obs| {
            obs.tracks[1].selected = true;
            obs.playback.time_pos = Some(15.7);
        },
        vec![],
    );
    sub_settings(&session);
    // The line comes on with its own delay, after which the seek was reckoned.
    assert_eq!(&handle.forwarded()[before + 2..], &[delay(1.0)]);
    handle.publish(
        |obs| {
            obs.playback.time_pos = Some(17.1);
            obs.subtitle_delay = 1.0;
        },
        vec![],
    );
    sub_settings(&session);
    assert_eq!(handle.forwarded().len(), before + 3);
    handle.publish(|obs| obs.playback.time_pos = Some(18.51), vec![]);
    sub_settings(&session);
    assert_eq!(&handle.forwarded()[before + 3..], &[primary_command(None)]);
    assert_eq!(fs::read_to_string(&path).unwrap(), contents);
    drop(session);
    let (again, another) = session_with_profile(dir.path());
    load_file(
        &again,
        &another,
        source,
        vec![mpv_sub(9, "he", "subrip", true, path.to_str(), true)],
    );
    assert!(another.forwarded().contains(&primary_command(None)));
    assert!(!another.forwarded().contains(&primary_command(Some(9))));
}

/// #1880. The subtitle was moved in an earlier opening and is off in this one.
#[test]
fn replay_from_off_knows_the_delay_from_before() {
    let dir = unique_temp_dir("okp-session-replay-kept");
    let path = dir.path().join("movie.he.srt");
    fs::write(&path, "1\n00:00:15,000 --> 00:00:17,500\nשלום\n").unwrap();
    let (session, handle) = session_with_profile(dir.path());
    let source = "/media/test.mkv";
    let track = |on| vec![mpv_sub(9, "he", "subrip", true, path.to_str(), on)];
    load_file(&session, &handle, source, track(true));
    session.dispatch(&Command::SetSubtitleDelay { seconds: 1.0 });
    session.dispatch(&primary_command(None));
    handle.publish(|obs| obs.tracks[0].selected = false, vec![]);
    load_file(&session, &handle, "/media/Other.mkv", vec![]);
    load_file(&session, &handle, source, track(false));
    handle.publish(|obs| obs.playback.time_pos = Some(17.0), vec![]);
    let before = handle.forwarded().len();
    assert!(matches!(
        subtitle_action(&session, SubtitleAction::ReplayDialogue {}),
        SubtitleActionResult::Done { .. }
    ));
    let seek = Command::Seek {
        seconds: 15.65,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    };
    assert_eq!(
        &handle.forwarded()[before..],
        &[primary_command(Some(9)), seek]
    );
}

#[test]
fn replay_of_a_paused_embedded_track_waits_for_the_seek_and_restores_pause() {
    let dir = unique_temp_dir("okp-session-replay-paused");
    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        "/media/paused.mkv",
        vec![mpv_sub(1, "en", "ass", false, None, true)],
    );
    handle.publish(
        |obs| {
            obs.playback.time_pos = Some(31.5);
            obs.playback.paused = true;
            obs.playback.speed = Some(1.25);
        },
        vec![],
    );
    let before = handle.forwarded().len();
    subtitle_action(&session, SubtitleAction::ReplayDialogue {});
    subtitle_action(&session, SubtitleAction::ReplayDialogue {});
    assert_eq!(
        &handle.forwarded()[before..],
        &[Command::Seek {
            seconds: 25.5,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact
        }]
    );
    handle.publish(|obs| obs.playback.time_pos = Some(25.5), vec![]);
    sub_settings(&session);
    assert_eq!(
        handle.forwarded().last(),
        Some(&Command::SetPaused { paused: false })
    );
    handle.publish(
        |obs| {
            obs.playback.paused = false;
            obs.playback.time_pos = Some(31.55);
        },
        vec![],
    );
    sub_settings(&session);
    assert_eq!(
        &handle.forwarded()[before + 1..],
        &[
            Command::SetPaused { paused: false },
            Command::SetPaused { paused: true }
        ]
    );
}

#[test]
fn manual_changes_or_a_new_source_own_the_clock_and_selection_during_replay() {
    for command in [
        primary_command(Some(2)),
        Command::SetPaused { paused: true },
        Command::Seek {
            seconds: 15.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        },
        open("/media/another.mkv"),
    ] {
        let dir = unique_temp_dir("okp-session-replay-manual");
        let (session, handle) = session_with_profile(dir.path());
        load_file(
            &session,
            &handle,
            "/media/first.mkv",
            vec![
                mpv_sub(1, "en", "ass", false, None, false),
                mpv_sub(2, "ru", "ass", false, None, false),
            ],
        );
        subtitle_action(&session, SubtitleAction::ReplayDialogue {});
        handle.publish(
            |obs| {
                obs.tracks[0].selected = true;
                obs.playback.time_pos = Some(0.1);
            },
            vec![],
        );
        sub_settings(&session);
        let before = handle.forwarded().len();
        session.dispatch(&command);
        handle.publish(|obs| obs.playback.time_pos = Some(2.0), vec![]);
        sub_settings(&session);
        let after = &handle.forwarded()[before..];
        assert_eq!(after.first(), Some(&command));
        let should_clear = matches!(command, Command::SetPaused { .. } | Command::Seek { .. });
        assert_eq!(
            after.contains(&primary_command(None)),
            should_clear,
            "{command:?}"
        );
    }
}

#[test]
fn failed_replay_seek_releases_the_temporary_selection_without_starting_the_movie() {
    let dir = unique_temp_dir("okp-session-replay-failure");
    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        "/media/first.mkv",
        vec![mpv_sub(1, "en", "ass", false, None, false)],
    );
    handle.publish(|obs| obs.playback.paused = true, vec![]);
    let before = handle.forwarded().len();
    subtitle_action(&session, SubtitleAction::ReplayDialogue {});
    let request_id = lock(&handle.forwarded).last().unwrap().1;
    handle.publish(
        |_| {},
        vec![MpvEvent::CommandReply {
            request_id,
            error: -12,
        }],
    );
    sub_settings(&session);
    let after = &handle.forwarded()[before..];
    assert_eq!(after.first(), Some(&primary_command(Some(1))));
    assert_eq!(after.last(), Some(&primary_command(None)));
    assert!(!after.contains(&Command::SetPaused { paused: false }));
}

#[test]
fn rejected_resume_restores_off_even_if_the_paused_engine_sends_no_more_events() {
    let dir = unique_temp_dir("okp-session-replay-resume-refused");
    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        "/media/paused.mkv",
        vec![mpv_sub(1, "en", "ass", false, None, false)],
    );
    handle.publish(|obs| obs.playback.paused = true, vec![]);
    assert!(matches!(
        subtitle_action(&session, SubtitleAction::ReplayDialogue {}),
        SubtitleActionResult::Done { .. }
    ));
    // Deliver just the seek observation, without allowing a second pump pass.
    let mut state = lock(&session.shared.state);
    let mut current = state.queue.published().clone();
    current.time_pos = Some(0.0);
    let before = handle.forwarded().len();
    *lock(&handle.refuse_with) = Some("Resume failed".to_owned());
    state.observe_dialogue(&*session.shared.engine, &current, Instant::now());
    assert_eq!(
        &handle.forwarded()[before..],
        &[Command::SetPaused { paused: false }, primary_command(None)]
    );
}

#[test]
fn secondary_pause_mode_keeps_the_track_selected_and_shows_it_for_playback_replays() {
    let dir = unique_temp_dir("okp-session-secondary-pause");
    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        "/media/test.mkv",
        vec![
            mpv_sub(1, "en", "ass", false, None, true),
            mpv_sub(2, "ru", "subrip", false, None, true),
        ],
    );
    handle.publish(|obs| obs.secondary_subtitle_id = Some(2), vec![]);
    let before = lock(&handle.subtitle_styles).len();
    let toggle = |enabled| subtitle_action(&session, SubtitleAction::SecondaryOnPause { enabled });
    assert!(matches!(toggle(true), SubtitleActionResult::Done { .. }));
    assert!(sub_settings(&session).secondary_on_pause);
    handle.publish(|obs| obs.playback.paused = true, vec![]);
    sub_settings(&session);
    handle.publish(|obs| obs.playback.paused = false, vec![]);
    sub_settings(&session);
    subtitle_action(&session, SubtitleAction::ReplayDialogue {});
    handle.publish(|obs| obs.playback.time_pos = Some(0.0), vec![]);
    sub_settings(&session);
    handle.publish(|obs| obs.playback.time_pos = Some(2.0), vec![]);
    sub_settings(&session);
    assert!(matches!(toggle(false), SubtitleActionResult::Done { .. }));
    let view = sub_settings(&session);
    assert!(!view.secondary_on_pause);
    assert!(
        view.secondary_tracks
            .iter()
            .any(|t| t.selected && t.id == Some(2))
    );
    let expected = ["no", "yes", "no", "yes", "no", "yes"]
        .map(|value| vec![("secondary-sub-visibility".to_owned(), value.to_owned())]);
    assert_eq!(&lock(&handle.subtitle_styles)[before..], &expected);
    assert!(lock(&handle.secondary_subtitles).is_empty());
}

#[test]
fn scene_selection_follows_the_primary_external_subtitle_and_generation() {
    let dir = unique_temp_dir("okp-scene-selection");
    let path = dir.path().join("Film.en.srt");
    let (session, handle) = session_with_profile(dir.path());
    let query = || session.query(&Query::SceneSelection {});
    assert!(matches!(
        query(),
        QueryResult::SceneSelection {
            path: None,
            track_id: None,
            ..
        }
    ));
    load_file(
        &session,
        &handle,
        "/media/Film.mkv",
        vec![mpv_sub(9, "en", "subrip", true, path.to_str(), true)],
    );
    let QueryResult::SceneSelection {
        path: Some(located),
        track_id: Some(9),
        source_generation,
        subtitle_carried: false,
        ..
    } = query()
    else {
        panic!("missing external track");
    };
    assert_eq!(located, path.to_str().unwrap());
    load_file(
        &session,
        &handle,
        "/media/Next.mkv",
        vec![mpv_sub(9, "en", "subrip", false, None, true)],
    );
    assert!(matches!(
        query(),
        QueryResult::SceneSelection {
            path: None,
            track_id: None,
            source_generation: generation,
            subtitle_carried: false,
            ..
        } if generation != source_generation
    ));
}

#[test]
fn server_subtitle_observation_includes_unselected_files_and_identifies_a_retry() {
    let dir = unique_temp_dir("okp-server-subtitle-observation");
    let (session, engine) = session_with_profile(dir.path());
    let source = "okpjellyfin://first/movie.mkv";
    let playback = || {
        let QueryResult::JellyfinSubtitlePlayback { playback } =
            session.query(&Query::JellyfinSubtitlePlayback { at_engine: false })
        else {
            panic!("missing subtitle observation");
        };
        playback.filter(|playback| playback.active)
    };
    let play = || {
        assert!(matches!(
            session.dispatch(&Command::Open {
                source: MediaSource::url(source),
                resume_from: None,
                audio_track: None,
                subtitle_track: None,
            }),
            DispatchResult::Accepted { .. }
        ));
        engine.publish(
            |observation| {
                observation.playback.duration = Some(60.0);
                observation.tracks = vec![
                    mpv_sub(1, "eng", "subrip", false, None, true),
                    mpv_sub(2, "rus", "subrip", true, Some("/media/movie.ru.srt"), false),
                ];
            },
            vec![MpvEvent::FileLoaded {
                video_dimensions: None,
            }],
        );
        assert!(wait_for(|| playback().is_some()));
        playback().unwrap()
    };
    assert!(playback().is_none());
    let first = play();
    assert_eq!(first.selected, Some(1));
    assert_eq!(first.tracks[1].file.as_deref(), Some("/media/movie.ru.srt"));
    for (last, settings, expected) in [
        (Some("off"), Some("rus"), None),
        (Some("heb"), Some("rus"), Some("heb,rus")),
        (Some("rus"), None, Some("rus")),
    ] {
        lock(&session.shared.state).hand_picked.set_wish(
            okp_core::hand_picked_tracks::SubtitleWish::new(last, settings),
        );
        assert_eq!(playback().unwrap().preferred.as_deref(), expected);
    }

    assert!(!first.again);
    assert!(matches!(
        subtitle_action(&session, SubtitleAction::RestoreSecondary { id: Some(2) }),
        SubtitleActionResult::Done { .. }
    ));
    *lock(&engine.subtitle_now) = Some((Some(1), -0.5));
    let QueryResult::JellyfinSubtitlePlayback {
        playback: Some(actual),
    } = session.query(&Query::JellyfinSubtitlePlayback { at_engine: true })
    else {
        panic!("missing engine observation");
    };
    assert_eq!(
        (actual.selected, actual.other, actual.delay),
        (Some(1), Some(2), -0.5)
    );
    // A normal open of the same address is a fresh play, while a retry keeps what the viewer asked for.
    let fresh = play();
    assert_ne!(fresh.opening, first.opening);
    assert!(!fresh.again);
    engine.publish(|_| {}, vec![ended(EndFileReason::Error(-13))]);
    assert!(wait_for(|| playback().is_none()));
    let retry = play();
    assert_ne!(retry.opening, fresh.opening);
    assert!(retry.again);
}

#[test]
fn the_mac_server_subtitle_rules_receive_the_carried_second_before_the_engine_selects_it() {
    let dir = unique_temp_dir("okp-mac-carried-second");
    let (session, engine) = session_with_profile(dir.path());
    lock(&session.shared.state).defer_server_secondary_subtitle = true;
    let first = "okpjellyfin://first/movie.mkv";
    let second = "okpjellyfin://second/movie.mkv";
    let loaded = |location| {
        assert!(
            wait_for(|| session
                .snapshot()
                .source
                .is_some_and(|source| source.location == location)),
            "never opened {location}"
        );
        engine.publish(
            |observation| {
                observation.playback.duration = Some(60.0);
                observation.tracks = vec![
                    mpv_sub(1, "eng", "subrip", false, None, true),
                    mpv_sub(2, "rus", "subrip", false, None, false),
                ];
            },
            vec![MpvEvent::FileLoaded {
                video_dimensions: None,
            }],
        );
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
    };
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: MediaSource::url(first),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    loaded(first);
    assert!(matches!(
        subtitle_action(&session, SubtitleAction::SelectSecondary { id: Some(2) }),
        SubtitleActionResult::Done { .. }
    ));
    let told_before = lock(&engine.secondary_subtitles).len();
    {
        let mut state = lock(&session.shared.state);
        let current = PlaylistItem::Url(first.to_owned());
        assert_eq!(
            state.playlist.queue_direct_play_items(
                vec![PlaylistItem::Url(second.to_owned())],
                Some(&current),
            ),
            crate::playlist::QueueOutcome::Queued(1)
        );
    }
    assert!(matches!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Next {},
        }),
        DispatchResult::Accepted { .. }
    ));
    loaded(second);
    let QueryResult::JellyfinSubtitlePlayback {
        playback: Some(playback),
    } = session.query(&Query::JellyfinSubtitlePlayback { at_engine: false })
    else {
        panic!("the bridge did not receive the film");
    };
    assert_eq!(playback.location, second);
    assert!(playback.carried_second);
    assert_eq!(playback.carried_second_id, Some(2));
    assert_eq!(playback.other, None);
    assert_eq!(lock(&engine.secondary_subtitles).len(), told_before);
}

#[test]
fn restoring_the_second_subtitle_on_one_queue_row_does_not_pick_it_for_the_next() {
    let dir = unique_temp_dir("okp-server-secondary-restore");
    let (session, engine) = session_with_profile(dir.path());
    let films = ["first", "second", "third"].map(|name| {
        let folder = dir.path().join(name);
        fs::create_dir(&folder).unwrap();
        let film = folder.join("film.mkv");
        fs::write(&film, "film").unwrap();
        film
    });
    let loaded = |path: &Path| {
        let location = path.to_str().unwrap();
        assert!(
            wait_for(|| session
                .snapshot()
                .source
                .is_some_and(|source| source.location == location)),
            "never opened {location}"
        );
        engine.publish(
            |observation| {
                observation.playback.duration = Some(60.0);
                observation.tracks = vec![
                    mpv_sub(1, "eng", "subrip", false, None, true),
                    mpv_sub(2, "rus", "subrip", false, None, false),
                ];
            },
            vec![MpvEvent::FileLoaded {
                video_dimensions: None,
            }],
        );
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
    };
    session.dispatch(&Command::Open {
        source: MediaSource::local(&films[0]),
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    loaded(&films[0]);
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Queue {
            sources: films[1..]
                .iter()
                .map(|film| MediaSource::local(film))
                .collect(),
            mode: QueueMode::Append,
        },
    });
    let next = || {
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Next {},
        })
    };
    next();
    loaded(&films[1]);
    assert!(matches!(
        subtitle_action(&session, SubtitleAction::RestoreSecondary { id: Some(2) }),
        SubtitleActionResult::Done { .. }
    ));
    let after_restore = lock(&engine.secondary_subtitles).len();
    assert_eq!(lock(&engine.secondary_subtitles).last(), Some(&Some(2)));
    next();
    loaded(&films[2]);
    assert!(!lock(&engine.secondary_subtitles)[after_restore..].contains(&Some(2)));
}

/// A film of a server has no subtitles as it loads: they come later.
#[test]
fn subtitles_turned_off_stay_off_in_a_row_that_has_none_yet() {
    for private in [false, true] {
        let dir = unique_temp_dir("okp-carried-off");
        let (session, fake) = session_with_profile(dir.path());
        // The same rule for any row: one of a server needs a server to get into the queue.
        // Each in a folder of its own, which would come into the queue by itself.
        let films = ["first", "second"].map(|it| dir.path().join(it).join("film.mkv"));
        for film in &films {
            fs::create_dir(film.parent().unwrap()).unwrap();
            fs::write(film, "film").unwrap();
        }
        let films = films.map(|film| film.to_str().unwrap().to_owned());
        let is_carried = || match session.query(&Query::SceneSelection {}) {
            QueryResult::SceneSelection {
                subtitle_carried, ..
            } => subtitle_carried,
            other => panic!("{other:?}"),
        };
        let plays = |film: &str| {
            let of_film = || {
                let source = session.snapshot().source;
                source.is_some_and(|source| source.location == film)
            };
            assert!(wait_for(of_film));
            fake.publish(
                |observation| {
                    observation.tracks.clear();
                    observation.playback.duration = Some(60.0);
                },
                vec![MpvEvent::FileLoaded {
                    video_dimensions: None,
                }],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Playing));
        };
        let be_private = |enabled| {
            session.dispatch(&Command::History {
                action: HistoryAction::SetPrivate { enabled },
            });
        };
        session.dispatch(&open(&films[0]));
        plays(&films[0]);
        let queued = session.dispatch(&Command::Playlist {
            action: PlaylistAction::Queue {
                sources: vec![MediaSource::local(Path::new(&films[1]))],
                mode: QueueMode::Append,
            },
        });
        assert_eq!(queued, DispatchResult::Applied {});
        assert!(!is_carried());
        if private {
            be_private(true);
        }
        session.dispatch(&Command::SelectTrack {
            kind: TrackKind::Subtitle,
            id: None,
        });
        if private {
            be_private(false);
        }
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Next {},
        });
        plays(&films[1]);
        // The queue of a private session is private to its end, and Off goes no further.
        assert!(is_carried(), "private: {private}");
        session.dispatch(&open(&films[0]));
        plays(&films[0]);
        assert!(!is_carried(), "private: {private}");
    }
}

/// #1765: a shell gives a film the language of the one before only within one run.
#[test]
fn a_subtitle_run_is_the_rows_of_one_queue_outside_a_private_session() {
    let dir = unique_temp_dir("okp-subtitle-run");
    let (session, fake) = session_with_profile(dir.path());
    // Each in a folder of its own, which would come into the queue by itself.
    let films = ["first", "second", "third"].map(|it| {
        let film = dir.path().join(it).join("film.mkv");
        fs::create_dir(film.parent().unwrap()).unwrap();
        fs::write(&film, "film").unwrap();
        film.to_str().unwrap().to_owned()
    });
    let plays = |film: &str| {
        assert!(wait_for(|| {
            let source = session.snapshot().source;
            source.is_some_and(|source| source.location == film)
        }));
        fake.publish(
            |observation| observation.playback.duration = Some(60.0),
            vec![MpvEvent::FileLoaded {
                video_dimensions: None,
            }],
        );
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        match session.query(&Query::SceneSelection {}) {
            QueryResult::SceneSelection { subtitle_run, .. } => subtitle_run,
            other => panic!("{other:?}"),
        }
    };
    let steps = |action| {
        let _ = session.dispatch(&Command::Playlist { action });
    };
    let be_private = |enabled| {
        session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled },
        });
    };
    session.dispatch(&open(&films[0]));
    let first = plays(&films[0]);
    steps(PlaylistAction::Queue {
        sources: films[1..]
            .iter()
            .map(|film| MediaSource::local(Path::new(film)))
            .collect(),
        mode: QueueMode::Append,
    });
    steps(PlaylistAction::Next {});
    assert_eq!(plays(&films[1]), first, "Next");
    steps(PlaylistAction::Previous {});
    assert_eq!(plays(&films[0]), first, "Previous");
    steps(PlaylistAction::Jump { index: 1 });
    assert_eq!(plays(&films[1]), first, "a click on a row");
    fake.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert_eq!(plays(&films[2]), first, "the end of a row");

    be_private(true);
    steps(PlaylistAction::Previous {});
    let private = plays(&films[1]);
    assert_ne!(private, first, "into a private session");
    be_private(false);
    steps(PlaylistAction::Previous {});
    let after = plays(&films[0]);
    assert!(after != private && after != first, "out of it");

    session.dispatch(&open(&films[2]));
    let public = plays(&films[2]);
    assert_ne!(public, after, "a queue after the private one");
    session.dispatch(&open(&films[0]));
    assert_ne!(plays(&films[0]), public, "a new queue");
}

#[test]
fn the_engine_is_asked_what_is_on_without_the_lock_and_only_for_the_open_film() {
    use std::sync::mpsc::channel;
    let dir = unique_temp_dir("okp-subtitle-now");
    let (session, fake) = session_with_profile(dir.path());
    let file = "/media/Film.rus.srt";
    let tracks = || {
        vec![
            mpv_sub(1, "eng", "subrip", false, None, true),
            mpv_sub(2, "rus", "subrip", true, Some(file), false),
        ]
    };
    load_file(&session, &fake, "/media/Film.mkv", tracks());
    let ask = || match session.query(&Query::SubtitleNow {}) {
        QueryResult::SubtitleNow { answer } => answer,
        other => panic!("{other:?}"),
    };
    assert_eq!(ask(), None, "it does not answer");
    *lock(&fake.subtitle_now) = Some((Some(2), -0.5));
    let opening = lock(&session.shared.state).source_generation;
    let query = r#"{"schema_version":1,"query":{"subtitle_now":{}}}"#;
    let reply: serde_json::Value = serde_json::from_str(&session.query_json(query)).unwrap();
    let answer = serde_json::json!({
        "source_generation": opening, "track_id": 2, "path": file, "delay": -0.5
    });
    assert_eq!(reply["result"]["subtitle_now"]["answer"], answer);
    *lock(&fake.subtitle_now) = Some((None, 0.0));
    let off = ask().unwrap();
    assert_eq!((off.track_id, off.path), (None, None));

    for another_opens in [false, true] {
        let (tell_asked, asked) = channel();
        let (answer, may_answer) = channel::<()>();
        let (tell_free, was_free) = channel();
        *lock(&fake.on_question) = Some(Box::new(move || {
            tell_asked.send(()).unwrap();
            let free = may_answer.recv_timeout(Duration::from_secs(20)).is_ok();
            tell_free.send(free).unwrap();
        }));
        std::thread::scope(|scope| {
            let question = scope.spawn(ask);
            asked.recv_timeout(Duration::from_secs(20)).unwrap();
            if another_opens {
                load_file(&session, &fake, "/media/Next.mkv", tracks());
            } else {
                session.query(&Query::Tracks {});
            }
            let _ = answer.send(());
            assert_eq!(question.join().unwrap().is_none(), another_opens);
        });
        assert!(
            was_free.recv().unwrap(),
            "the session waited for the engine"
        );
    }
}

#[test]
fn drift_uses_two_live_anchors_across_searches_and_never_edits_the_source_or_delay() {
    let dir = unique_temp_dir("okp-session-drift");
    let path = dir.path().join("movie.srt");
    let contents =
        "1\n00:00:10,000 --> 00:00:12,000\nFirst\n\n2\n00:00:30,000 --> 00:00:32,000\nSecond\n";
    fs::write(&path, contents).unwrap();
    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        "/media/movie.mkv",
        vec![mpv_sub(1, "en", "subrip", true, path.to_str(), true)],
    );
    let before = handle.forwarded();
    let anchor = |hit: &SubtitleCueMatchView, first| {
        subtitle_action(
            &session,
            SubtitleAction::DriftAnchor {
                cue_index: hit.cue_index,
                context: hit.context,
                first,
            },
        )
    };
    let first = search_hit(&session, "first");
    handle.publish(
        |obs| {
            obs.playback.paused = true;
            obs.playback.time_pos = Some(11.0);
        },
        vec![],
    );
    assert!(matches!(
        anchor(&first, false),
        SubtitleActionResult::Unavailable { .. }
    ));
    assert!(matches!(
        anchor(&first, true),
        SubtitleActionResult::Done { .. }
    ));
    let second = search_hit(&session, "second");
    handle.publish(|obs| obs.playback.time_pos = Some(31.5), vec![]);
    assert!(matches!(
        anchor(&first, false),
        SubtitleActionResult::Unavailable { .. }
    ));
    let SubtitleActionResult::RetimedSrt { text } = anchor(&second, false) else {
        panic!("Expected corrected subtitle copy");
    };
    assert_eq!(
        text,
        "1\n00:00:11,000 --> 00:00:13,050\nFirst\n\n2\n00:00:31,500 --> 00:00:33,550\nSecond\n\n"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), contents);
    assert_eq!(handle.forwarded(), before);
    fs::write(&path, contents.replace("First", "Other")).unwrap();
    assert!(matches!(
        anchor(&second, false),
        SubtitleActionResult::Unavailable { .. }
    ));
    let after = search_hit(&session, "second");
    assert!(matches!(
        anchor(&after, false),
        SubtitleActionResult::Unavailable { .. }
    ));
}

#[test]
fn the_engine_has_the_layout_of_an_ass_file_before_it_is_asked_to_show_it() {
    use okp_mpv::SubtitleLayout::KeepAuthored;
    let dir = unique_temp_dir("okp-session-ass-before");
    let (session, fake) = session_with_profile(dir.path());
    let choose = |id| {
        let kind = TrackKind::Subtitle;
        assert!(matches!(
            session.dispatch(&Command::SelectTrack { kind, id }),
            DispatchResult::Accepted { .. }
        ));
    };
    let second = |id| {
        subtitle_action(&session, SubtitleAction::SelectSecondary { id });
    };
    let ways: [(&str, &dyn Fn()); 3] = [
        ("as the first", &|| choose(Some(2))),
        ("as the second", &|| second(Some(2))),
        ("from a file", &|| {
            let path = dir.path().join("Film.ass");
            fs::write(&path, "[Events]\n").unwrap();
            let path = path.to_str().unwrap().to_owned();
            assert!(matches!(
                session.dispatch(&Command::AddSubtitle { path }),
                DispatchResult::Accepted { .. }
            ));
        }),
    ];
    // Only a second one leaves the text on the screen: that one has to keep its lines.
    let stays = [&[][..], &[(SubtitlePlace::First, 1)], &[]];
    for (count, (way, go)) in ways.into_iter().enumerate() {
        let film = format!("/media/{count}.mkv");
        let text = mpv_sub(1, "en", "subrip", false, None, true);
        let styled = mpv_sub(2, "en", "ass", false, None, false);
        load_file(&session, &fake, &film, vec![text, styled]);
        assert!(wait_for(|| sub_settings(&session).primary_tracks.len() == 3));
        lock(&fake.subtitle_layouts).clear();
        lock(&fake.stayed).clear();
        lock(&fake.forwarded).clear();
        go();
        assert_eq!(*lock(&fake.stayed), stays[count], "{way}");
        // Nobody has touched the text: no choice of it is made, so none is written down.
        let off = |command: &Command| matches!(command, Command::SelectTrack { id: None, .. });
        assert!(!fake.forwarded().iter().any(off), "{way}");
        // The engine of this test goes on showing the text.
        for _ in 0..5 {
            session.snapshot();
        }
        assert_eq!(*lock(&fake.subtitle_layouts), [KeepAuthored], "{way}");
        choose(None);
        choose(Some(1));
    }
}

/// #1809: the viewer chooses another text, or Off, and at once the ASS as the second one. The engine
/// still reports the text before: that one must not come back in the place of the choice. The same for
/// what was chosen while the player went over to a copy of the page.
#[test]
fn a_subtitle_chosen_just_before_the_second_one_is_the_one_that_stays() {
    for chosen in [Some(3), None] {
        for queued in [false, true] {
            let case = format!("{chosen:?}, queued: {queued}");
            let dir = unique_temp_dir("okp-session-just-before");
            let (session, fake) = session_with_profile(dir.path());
            let tracks = vec![
                mpv_sub(1, "en", "subrip", false, None, true),
                mpv_sub(2, "en", "ass", false, None, false),
                mpv_sub(3, "ru", "subrip", false, None, false),
            ];
            load_file(&session, &fake, "/media/film.mkv", tracks);
            assert!(wait_for(|| sub_settings(&session).primary_tracks.len() == 4));
            lock(&fake.stayed).clear();
            let (kind, id) = (TrackKind::Subtitle, chosen);
            if queued {
                let actions = vec![
                    PendingSwitchAction::SelectTrack {
                        kind,
                        id,
                        request_id: 1,
                    },
                    PendingSwitchAction::SelectSecondarySubtitle {
                        id: Some(2),
                        request_id: 2,
                    },
                ];
                let engine = FakeEngine(Arc::clone(&fake));
                let mut state = lock(&session.shared.state);
                state.replay_switch_actions_and_seeks(&engine, 0.0, actions, Vec::new());
            } else {
                session.dispatch(&Command::SelectTrack { kind, id });
                subtitle_action(&session, SubtitleAction::SelectSecondary { id: Some(2) });
            }
            let expected: Vec<_> = chosen
                .map(|id| (SubtitlePlace::First, id))
                .into_iter()
                .collect();
            assert_eq!(*lock(&fake.stayed), expected, "{case}");
            assert_eq!(*lock(&fake.secondary_subtitles), [Some(2)], "{case}");
        }
    }
}

/// #1809: the text stays on while the ASS comes on as the second one. When the engine fails there, the
/// viewer hears of it, and the text that was chosen is still the one that is kept.
#[test]
fn a_subtitle_that_did_not_stay_is_told() {
    let dir = unique_temp_dir("okp-session-stays");
    let (session, fake) = session_with_profile(dir.path());
    let text = mpv_sub(1, "en", "subrip", false, None, true);
    let styled = mpv_sub(2, "en", "ass", false, None, false);
    load_file(&session, &fake, "/media/film.mkv", vec![text, styled]);
    assert!(wait_for(|| sub_settings(&session).primary_tracks.len() == 3));
    let errors = || {
        let events = session.drain_events();
        let is_error = |event: &&Event| matches!(event, Event::Error { .. });
        events.iter().filter(is_error).count()
    };
    errors();
    fake.refuse_layout.store(true, Ordering::SeqCst);
    subtitle_action(&session, SubtitleAction::SelectSecondary { id: Some(2) });
    assert_eq!(errors(), 1);
    assert_eq!(*lock(&fake.secondary_subtitles), [Some(2)]);
}

/// #1809: the engine takes the layout of the track that the film turns on by itself, and then the
/// film gets back what the viewer had chosen.
#[test]
fn what_the_viewer_chose_changes_the_layout_at_most_once_after_the_engines_guess() {
    use okp_mpv::SubtitleLayout::{self, FollowText, KeepAuthored};
    type Tracks = [(i64, &'static str); 2];
    type Case = (
        &'static str,
        [Option<Option<i64>>; 2],
        SubtitleLayout,
        &'static [SubtitleLayout],
    );
    let of_film: Tracks = [(1, "subrip"), (2, "ass")];
    let styled = Some(Some(2));
    let text = Some(Some(1));
    // What was chosen as the first and the second one, the guess, and what is sent after it.
    let cases: [Case; 6] = [
        ("a text", [text, None], KeepAuthored, &[FollowText]),
        ("the same text", [text, None], FollowText, &[]),
        ("off", [Some(None), None], KeepAuthored, &[]),
        ("the ASS", [styled, None], KeepAuthored, &[]),
        (
            "the ASS, guessed wrong",
            [styled, None],
            FollowText,
            &[KeepAuthored],
        ),
        ("a text and the ASS", [text, styled], KeepAuthored, &[]),
    ];
    for (case, [first, second], guess, expected) in cases {
        let dir = unique_temp_dir("okp-session-layout-guess");
        let (session, fake) = session_with_profile(dir.path());
        let tracks = |shown: &[i64]| {
            of_film.map(|(id, codec)| mpv_sub(id, "en", codec, false, None, shown.contains(&id)))
        };
        load_file(&session, &fake, "/media/film.mkv", tracks(&[2]).to_vec());
        assert!(wait_for(|| sub_settings(&session).primary_tracks.len() == 3));
        if let Some(id) = first {
            let kind = TrackKind::Subtitle;
            session.dispatch(&Command::SelectTrack { kind, id });
        }
        if let Some(id) = second {
            // The engine shows the first one by now: the session offers no track twice.
            let shown = tracks(&[first.flatten().unwrap()]).to_vec();
            fake.publish(|obs| obs.tracks = shown, Vec::new());
            let on = |id| {
                sub_settings(&session)
                    .primary_tracks
                    .iter()
                    .any(|it| it.id == id && it.selected)
            };
            assert!(wait_for(|| on(first.flatten())));
            let result = subtitle_action(&session, SubtitleAction::SelectSecondary { id });
            assert!(
                !matches!(result, SubtitleActionResult::Unavailable { .. }),
                "{result:?}"
            );
        }
        load_file(&session, &fake, "/media/other.mkv", Vec::new());
        lock(&fake.subtitle_layouts).clear();
        lock(&fake.forwarded).clear();
        *lock(&fake.layout_now) = Some(guess);
        // The film turns its ASS on by itself.
        load_file(&session, &fake, "/media/film.mkv", tracks(&[2]).to_vec());
        for _ in 0..5 {
            session.snapshot();
        }
        let shown: Vec<_> = [first, second].into_iter().flatten().flatten().collect();
        fake.publish(
            |obs| {
                obs.tracks = tracks(&shown).to_vec();
                obs.secondary_subtitle_id = second.flatten();
            },
            Vec::new(),
        );
        for _ in 0..5 {
            session.snapshot();
        }
        assert_eq!(*lock(&fake.subtitle_layouts), expected, "{case}");
        let asked = lock(&fake.forwarded).iter().any(|(command, _)| {
            matches!(command, Command::SelectTrack { kind: TrackKind::Subtitle, id } if Some(*id) == first)
        });
        assert!(asked, "{case}: the choice came back");
    }
}

/// #1809: the layout of two subtitles is there before the film begins, so the engine is told before
/// the load which ones the film gets back, or gets along the queue.
#[test]
fn the_engine_is_told_with_the_load_which_subtitles_the_film_will_get() {
    let dir = unique_temp_dir("okp-session-expected");
    let films = ["first", "second", "third", "own"];
    let films = films.map(|it| dir.path().join(it).join("film.mkv"));
    for film in &films {
        fs::create_dir(film.parent().unwrap()).unwrap();
        fs::write(film, "film").unwrap();
    }
    let films = films.map(|film| film.to_str().unwrap().to_owned());
    let (session, fake) = session_with_profile(dir.path());
    let tracks = |shown: &[i64]| {
        let of_film = [(1, "subrip"), (2, "ass")];
        of_film
            .map(|(id, codec)| mpv_sub(id, "en", codec, false, None, shown.contains(&id)))
            .to_vec()
    };
    let said = |tracks: &[okp_mpv::Track]| lock(&fake.expected).take().map(|ask| ask(tracks));
    let nothing = Some([None, None]);
    let both = Some([Some(Some(1)), Some(Some(2))]);
    let load = |film: &str| {
        load_file(&session, &fake, film, tracks(&[1]));
        assert!(wait_for(|| sub_settings(&session).primary_tracks.len() == 3));
    };

    load(&films[0]);
    let none = Some([Some(None), None]);
    assert_eq!(said(&tracks(&[])), none, "nobody has chosen anything");
    let (kind, id) = (TrackKind::Subtitle, Some(1));
    session.dispatch(&Command::SelectTrack { kind, id });
    let result = subtitle_action(&session, SubtitleAction::SelectSecondary { id: Some(2) });
    assert!(
        !matches!(result, SubtitleActionResult::Unavailable { .. }),
        "{result:?}"
    );

    // The next one of the queue has the same tracks, and History does not know it.
    let next = |film: &str| {
        let queued = session.dispatch(&Command::Playlist {
            action: PlaylistAction::Queue {
                sources: vec![MediaSource::local(Path::new(film))],
                mode: QueueMode::Append,
            },
        });
        assert_eq!(queued, DispatchResult::Applied {});
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Next {},
        });
    };
    next(&films[1]);
    assert_eq!(said(&tracks(&[])), both, "along the queue");

    // What the viewer opens next has nothing of that queue but the language that was chosen last.
    load(&films[2]);
    let last = Some([Some(Some(1)), None]);
    assert_eq!(said(&tracks(&[])), last, "a queue of its own");

    // Back from History, and only the tracks that the film has.
    load(&films[0]);
    assert_eq!(said(&tracks(&[])), both, "from History");
    load(&films[2]);
    session.dispatch(&open(&films[0]));
    assert_eq!(
        said(&tracks(&[])[..1]),
        Some([Some(Some(1)), None]),
        "the ASS is gone"
    );

    // A link that names a subtitle has its own way, and nothing is left for the load after it.
    let named = match open(&films[0]) {
        Command::Open { source, .. } => Command::Open {
            source,
            resume_from: None,
            audio_track: None,
            subtitle_track: Some(2),
        },
        other => panic!("{other:?}"),
    };
    session.dispatch(&named);
    assert!(said(&tracks(&[])).is_none(), "named by the link");
    assert!(lock(&fake.expects).is_none());

    // The engine refuses the film, or the address of a page is looked up first: what was said for
    // those does not wait for another load.
    *lock(&fake.refuse_with) = Some("refused".to_owned());
    session.dispatch(&open(&films[0]));
    assert!(lock(&fake.expects).is_none(), "refused");
    session.dispatch(&Command::Open {
        source: MediaSource {
            kind: SourceKind::Url,
            location: "https://www.youtube.com/watch?v=aaaaaaaaaaa".to_owned(),
            path_bytes: None,
        },
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    assert!(lock(&fake.expects).is_none(), "a page");

    // One of the queue that has choices of its own in History keeps to them.
    load(&films[3]);
    let (kind, id) = (TrackKind::Subtitle, None);
    session.dispatch(&Command::SelectTrack { kind, id });
    load(&films[0]);
    next(&films[3]);
    let own = said(&tracks(&[]));
    assert_eq!(own, Some([Some(None), None]), "its own choices");

    // Off is a choice too.
    load(&films[2]);
    load(&films[0]);
    let (kind, id) = (TrackKind::Subtitle, None);
    session.dispatch(&Command::SelectTrack { kind, id });
    load(&films[2]);
    session.dispatch(&open(&films[0]));
    let off = said(&tracks(&[])).unwrap();
    assert_eq!(off[0], Some(None), "Off");

    // A private session takes nothing from History. That the subtitles are off counts there too.
    session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled: true },
    });
    session.dispatch(&open(&films[0]));
    assert_eq!(
        said(&tracks(&[])),
        Some([Some(None), None]),
        "a private session"
    );

    // The page that is open is opened once more: it had its turn, and gets nothing of the queue.
    load(&films[2]);
    let (kind, id) = (TrackKind::Subtitle, Some(1));
    session.dispatch(&Command::SelectTrack { kind, id });
    subtitle_action(&session, SubtitleAction::SelectSecondary { id: Some(2) });
    lock(&session.shared.state).forward_load_with_options(
        &FakeEngine(Arc::clone(&fake)),
        &open(&films[2]),
        HistoryOpenIntent::Automatic,
        None,
        ForwardLoadOptions {
            same_page: true,
            ..ForwardLoadOptions::default()
        },
        None,
    );
    assert_eq!(said(&tracks(&[])), nothing, "the same page");
}

/// #1809: two episodes in a row whose tracks are alike. While the second one opens, the engine still
/// reports the tracks of the first, and has taken the layout of the second already.
#[test]
fn what_is_seen_while_a_film_opens_is_not_taken_for_its_own_tracks() {
    use okp_mpv::SubtitleLayout::{self, FollowText, KeepAuthored};
    type Case = (
        &'static str,
        [&'static str; 2],
        bool,
        SubtitleLayout,
        &'static [SubtitleLayout],
    );
    // The codecs of both, whether the engine guesses before anybody looks, its guess, what is sent.
    let cases: [Case; 6] = [
        (
            "an ASS after an ASS, guessed wrong",
            ["ass", "ass"],
            false,
            FollowText,
            &[KeepAuthored],
        ),
        (
            "a text after a text, guessed wrong",
            ["subrip", "subrip"],
            false,
            KeepAuthored,
            &[FollowText],
        ),
        (
            "the same at once",
            ["ass", "ass"],
            true,
            FollowText,
            &[KeepAuthored],
        ),
        (
            "a text after an ASS, guessed right",
            ["ass", "subrip"],
            true,
            FollowText,
            &[],
        ),
        (
            "an ASS after a text, guessed right",
            ["subrip", "ass"],
            true,
            KeepAuthored,
            &[],
        ),
        (
            "a text after an ASS, looked at before",
            ["ass", "subrip"],
            false,
            FollowText,
            &[],
        ),
    ];
    for (case, [first, second], at_once, guess, expected) in cases {
        let dir = unique_temp_dir("okp-session-layout-opening");
        let (session, fake) = session_with_profile(dir.path());
        let tracks = |codec| vec![mpv_sub(2, "en", codec, false, None, true)];
        load_file(&session, &fake, "/media/first.mkv", tracks(first));
        let right = if first == "ass" {
            KeepAuthored
        } else {
            FollowText
        };
        assert!(wait_for(|| {
            session.snapshot();
            lock(&fake.layout_now).unwrap_or(FollowText) == right
        }));
        lock(&fake.subtitle_layouts).clear();
        if at_once {
            *lock(&fake.guess_at_open) = Some(guess);
        }
        let _ = session.dispatch(&open("/media/second.mkv"));
        let look = |times: usize| {
            for _ in 0..times {
                fake.publish(|obs| obs.playback.time_pos = None, Vec::new());
                session.next_wake();
                session.snapshot();
            }
        };
        look(3);
        *lock(&fake.layout_now) = Some(guess);
        look(3);
        assert!(
            lock(&fake.subtitle_layouts).is_empty(),
            "{case}, while it opens"
        );
        fake.publish(
            |obs| {
                obs.tracks = tracks(second);
                obs.playback.duration = Some(60.0);
                obs.playback.time_pos = Some(0.1);
            },
            vec![MpvEvent::FileLoaded {
                video_dimensions: None,
            }],
        );
        assert!(
            wait_for(|| session.snapshot().status == Status::Playing),
            "{case}"
        );
        session.next_wake();
        session.next_wake();
        assert_eq!(*lock(&fake.subtitle_layouts), expected, "{case}");
    }
}

#[test]
fn a_layout_that_the_engine_refused_is_asked_for_again() {
    use okp_mpv::SubtitleLayout::KeepAuthored;
    let dir = unique_temp_dir("okp-session-layout-refused");
    let (session, fake) = session_with_profile(dir.path());
    fake.refuse_layout.store(true, Ordering::SeqCst);
    let styled = mpv_sub(1, "en", "ass", false, None, true);
    load_file(&session, &fake, "/media/film.mkv", vec![styled]);
    session.snapshot();
    assert!(lock(&fake.subtitle_layouts).is_empty());
    fake.refuse_layout.store(false, Ordering::SeqCst);
    assert!(wait_for(|| {
        fake.publish(|obs| obs.playback.time_pos = Some(2.0), Vec::new());
        *lock(&fake.subtitle_layouts) == [KeepAuthored]
    }));
}

#[test]
fn a_styled_file_is_searched_stepped_through_and_retimed_as_plain_text() {
    let dir = unique_temp_dir("okp-session-ass-search");
    let path = dir.path().join("Jellyfin-3.eng.ass");
    let script = "[Events]\nFormat: Layer, Start, End, Style, Text\n\
        Dialogue: 0,0:00:30.00,0:00:32.00,Default,{\\c&H0000FF&}Second, then\n\
        Dialogue: 0,0:00:10.00,0:00:12.00,Default,First\n";
    fs::write(&path, script).unwrap();
    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        "/media/movie.mkv",
        vec![mpv_sub(1, "en", "ass", true, path.to_str(), true)],
    );
    let anchor = |hit: &SubtitleCueMatchView, first| {
        let (cue_index, context) = (hit.cue_index, hit.context);
        let action = SubtitleAction::DriftAnchor {
            cue_index,
            context,
            first,
        };
        subtitle_action(&session, action)
    };
    let at = |seconds| {
        handle.publish(
            |obs| {
                obs.playback.paused = true;
                obs.playback.time_pos = Some(seconds);
            },
            vec![],
        );
    };
    let first = search_hit(&session, "first");
    at(11.0);
    let SubtitleActionResult::Done { message, .. } = anchor(&first, true) else {
        panic!("the first point was refused");
    };
    assert!(message.contains("without the colours"), "{message}");
    let second = search_hit(&session, "second, then");
    assert_eq!(second.text, "Second, then");
    at(31.5);
    let SubtitleActionResult::RetimedSrt { text } = anchor(&second, false) else {
        panic!("Expected corrected subtitle copy");
    };
    assert_eq!(
        text,
        "1\n00:00:11,000 --> 00:00:13,050\nFirst\n\n2\n00:00:31,500 --> 00:00:33,550\nSecond, then\n\n"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), script);
}

#[test]
fn dialogue_replay_refuses_a_live_source_without_a_track_or_timeline_change() {
    let dir = unique_temp_dir("okp-session-replay-live");
    let (session, handle) = session_with_profile(dir.path());
    load_file(
        &session,
        &handle,
        "/media/live.mkv",
        vec![mpv_sub(1, "en", "ass", false, None, false)],
    );
    handle.publish(|obs| obs.playback.seekable = Some(false), vec![]);
    let before = handle.forwarded();
    assert!(matches!(
        subtitle_action(&session, SubtitleAction::ReplayDialogue {}),
        SubtitleActionResult::Unavailable { .. }
    ));
    assert_eq!(handle.forwarded(), before);
}

#[test]
fn an_empty_search_offers_the_lines_around_this_moment_and_any_of_them_can_be_synced() {
    let dir = unique_temp_dir("okp-session-nearby");
    let (session, fake) = session_with_profile(dir.path());
    let srt = dir.path().join("film.srt");
    let text: String = (0..30)
        .map(|n| {
            let (minute, second) = (n * 10 / 60, n * 10 % 60);
            format!(
                "{}\n00:{minute:02}:{second:02},000 --> 00:{minute:02}:{:02},000\nСтрока {n}\n\n",
                n + 1,
                second + 2
            )
        })
        .collect();
    // Not UTF-8: such a file could not be searched at all.
    let windows_1251 = |c: char| match u32::from(c) {
        code @ 0x410..=0x44f => u8::try_from(code - 0x410 + 0xc0).unwrap(),
        code => u8::try_from(code).unwrap(),
    };
    fs::write(&srt, text.chars().map(windows_1251).collect::<Vec<_>>()).unwrap();
    let film = dir.path().join("film.mp4");
    let track = mpv_sub(1, "ru", "subrip", true, srt.to_str(), true);
    load_file(&session, &fake, film.to_str().unwrap(), vec![track]);
    let nearby = || {
        let query = Query::SubtitleSearch {
            query: " ".to_owned(),
            limit: None,
        };
        let QueryResult::SubtitleSearch { search } = session.query(&query) else {
            panic!("expected subtitle search result");
        };
        assert!(search.available, "{}", search.status);
        assert_eq!(search.status, "Lines around this moment");
        search.matches
    };
    fake.publish(
        |observation| {
            observation.playback.duration = Some(300.0);
            observation.playback.time_pos = Some(102.4);
        },
        vec![],
    );
    assert!(wait_for(|| session.snapshot().time_pos == Some(102.4)));
    let lines = nearby();
    let numbers: Vec<_> = lines.iter().map(|line| line.cue_index).collect();
    assert_eq!(numbers, [7, 8, 9, 10, 11, 12, 13, 14, 15]);
    assert_eq!(lines[3].text, "Строка 10");
    // The viewer hears line 12, which the late subtitles show in 17.6 seconds.
    let heard = SubtitleAction::SyncCue {
        cue_index: 12,
        context: lines[5].context,
    };
    let SubtitleActionResult::Done { settings, .. } = subtitle_action(&session, heard) else {
        panic!("the line was not synced");
    };
    assert!((settings.delay.value - (102.4 - 120.0)).abs() < 1e-6);
    // The list goes by the subtitle's clock, so line 12 is the current one now.
    assert_eq!(nearby()[3].cue_index, 12);
}

#[test]
fn lines_follow_their_text_except_in_the_tracks_that_would_come_out_wrong() {
    let dir = unique_temp_dir("okp-session-direction");
    let (session, fake) = session_with_profile(dir.path());
    let write = |name: &str, line: &str| {
        let path = dir.path().join(name);
        fs::write(&path, format!("1\n00:00:01,000 --> 00:00:02,000\n{line}\n")).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let natural = write("natural.srt", "שלום, עולם.");
    let reordered = write("reordered.srt", ".שלום, עולם");
    let films = std::cell::Cell::new(0);
    let seen = |tracks: Vec<okp_mpv::Track>| {
        films.set(films.get() + 1);
        let film = dir.path().join(format!("{}.mkv", films.get()));
        let count = tracks.len() + 1;
        load_file(&session, &fake, film.to_str().unwrap(), tracks);
        assert!(wait_for(
            || sub_settings(&session).primary_tracks.len() == count
        ));
    };
    use okp_mpv::SubtitleLayout::{FollowText, FromTheLeft, KeepAuthored};
    let last = |expected: okp_mpv::SubtitleLayout| {
        assert!(wait_for(|| {
            session.snapshot();
            lock(&fake.subtitle_layouts).last() == Some(&expected)
        }));
    };
    let srt = |id, file: &str| mpv_sub(id, "he", "subrip", true, Some(file), true);
    seen(vec![srt(1, &natural)]);
    assert!(
        lock(&fake.subtitle_layouts).is_empty(),
        "as the engine begins"
    );
    seen(vec![srt(1, &reordered)]);
    last(FromTheLeft);
    seen(vec![mpv_sub(1, "he", "subrip", false, None, true)]);
    last(FollowText);
    seen(vec![mpv_sub(1, "he", "ass", false, None, true)]);
    last(KeepAuthored);
    seen(vec![srt(1, &natural)]);
    last(FollowText);
    // One setting for both, and an ASS file keeps what its styles say.
    let ass = |selected| mpv_sub(2, "ru", "ass", false, None, selected);
    seen(vec![srt(1, &natural), ass(true)]);
    last(KeepAuthored);
    seen(vec![srt(1, &reordered), ass(true)]);
    last(FromTheLeft);
    // A track that is only offered does not count.
    seen(vec![srt(1, &natural), ass(false)]);
    last(FollowText);
    // Where the engine does not offer it, nothing is read or sent.
    let sent = lock(&fake.subtitle_layouts).len();
    fake.no_text_direction.store(true, Ordering::SeqCst);
    seen(vec![mpv_sub(1, "he", "ass", false, None, true)]);
    assert_eq!(lock(&fake.subtitle_layouts).len(), sent);
}

/// The files of a handoff come a moment after the viewer has turned another subtitle on. That one keeps its own
/// delay, and does not get the one from before.
#[test]
fn a_subtitle_that_is_chosen_during_a_handoff_keeps_its_own_delay() {
    use crate::local_handoff::PendingHandoffSubtitles;
    use okp_core::replay_handoff::SelectedTrackIntent;
    let dir = unique_temp_dir("okp-session-own-delay-handoff");
    let (session, handle) = session_with_profile(dir.path());
    let tracks = |on: i64, late: bool| {
        let mut tracks = vec![
            mpv_sub(1, "en", "subrip", false, None, on == 1),
            mpv_sub(2, "he", "subrip", false, None, on == 2),
        ];
        if late {
            tracks.push(mpv_sub(
                3,
                "und",
                "subrip",
                true,
                Some("/media/late.srt"),
                false,
            ));
        }
        tracks
    };
    load_file(&session, &handle, "/media/test.mkv", tracks(1, false));
    let delay = |seconds| Command::SetSubtitleDelay { seconds };
    session.dispatch(&delay(0.25));
    handle.publish(|obs| obs.subtitle_delay = 0.25, vec![]);
    {
        let mut state = lock(&session.shared.state);
        let first = state.tracks.subtitle_intent(Some(1));
        state.handoff_waits_for(Some(PendingHandoffSubtitles {
            expected_external_paths: vec!["/media/late.srt".to_owned()],
            subtitle_intent: first,
            secondary_subtitle_intent: SelectedTrackIntent::Off,
            subtitle_delay: 0.25,
            strict: false,
            deadline: Instant::now() + Duration::from_secs(30),
        }));
    }
    session.dispatch(&primary_command(Some(2)));
    handle.publish(
        |obs| {
            obs.tracks = tracks(2, false);
            obs.subtitle_delay = 0.0;
        },
        vec![],
    );
    session.snapshot();
    handle.publish(|obs| obs.tracks = tracks(2, true), vec![]);
    assert!(wait_for(|| lock(&session.shared.state)
        .pending_handoff_subtitles
        .is_none()));
    for _ in 0..5 {
        session.snapshot();
        thread::sleep(Duration::from_millis(20));
    }
    let mut sent = handle.forwarded();
    sent.retain(|it| matches!(it, Command::SetSubtitleDelay { .. }));
    assert_eq!(sent, [delay(0.25), delay(0.0)]);
}

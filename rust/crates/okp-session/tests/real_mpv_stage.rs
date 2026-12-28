//! Rehearsal must use a real player loop. Querying a position cannot advance
//! the pass, and stopping rehearsal must never clear a user's own A–B points.
mod common;

use common::{engine_lock, headless_config, tone_fixture, wait_for, write_media_fixture};
use okp_core::lrc::practice::{Hints, Part, Role};
use okp_session::Session;
use okp_session::protocol::{
    Command, DispatchResult, LyricsAction, LyricsLookupView, MediaSource, MpvOption, Query,
    QueryResult, SeekDetailsAction, SeekDetailsActionResult, SeekMode, SeekPrecision, Status,
};
use okp_test_fixtures::unique_temp_dir;

fn stage(session: &Session) -> LyricsLookupView {
    match session.query(&Query::LyricsStage { at: None }) {
        QueryResult::LyricsStage { lyrics } => lyrics,
        other => panic!("unexpected stage response: {other:?}"),
    }
}

#[test]
fn rehearsal_uses_mpv_and_fades_only_after_an_actual_wrap() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-stage-rehearsal");
    write_media_fixture(root.path());
    let audio = tone_fixture(root.path());
    std::fs::write(
        audio.with_extension("lrc"),
        "[00:00.30]<00:00.20>Sing <00:00.70>again\n[00:01.60]Answer\n",
    )
    .unwrap();
    // The null output normally buffers 200 ms. Its queued samples can leave
    // the paused audio-only clock that far behind a seek after a real wrap.
    // Keep the simulated device delay below the manual-marker tolerance.
    let mut config = headless_config(root.path());
    config.mpv_options.push(MpvOption {
        name: "ao-null-buffer".into(),
        value: "0.04".into(),
    });
    let session = Session::new(&config).unwrap();
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: MediaSource::local(&audio),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(wait_for(
        || session.snapshot().status == Status::Paused && stage(&session).lines.len() == 2
    ));
    let generation = stage(&session).generation;
    let act = |action| session.dispatch(&Command::Lyrics { action });
    assert_eq!(
        act(LyricsAction::Practice {
            generation,
            role: Role::A,
            hints: Hints::Fade
        }),
        DispatchResult::Applied {}
    );
    let start = |generation, guide| {
        act(LyricsAction::LoopPhrase {
            generation,
            first_line: 0,
            line_count: 1,
            guide,
        })
    };
    assert!(matches!(
        start(generation + 1, false),
        DispatchResult::Rejected { .. }
    ));
    assert!(matches!(
        start(generation, true),
        DispatchResult::Rejected { .. }
    ));
    let points = || match session.query(&Query::SeekDetails {}) {
        QueryResult::SeekDetails { view } => (view.ab_loop.a, view.ab_loop.b),
        other => panic!("unexpected seek details: {other:?}"),
    };
    let check_manual_marker = |phase: &str| {
        // A marker requires a settled playback clock. Immediately after an mpv
        // loop wraps the engine is seeking and may have no current PTS yet.
        let before = session.snapshot();
        let seek = session.dispatch(&Command::Seek {
            seconds: 0.8,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        });
        assert!(
            matches!(seek, DispatchResult::Accepted { .. }),
            "{phase}: {seek:?}"
        );
        assert!(
            wait_for(|| session
                .snapshot()
                .time_pos
                .is_some_and(|at| (at - 0.8).abs() < 0.15)),
            "{phase} seek {seek:?}, before={before:?}, after={:?}, points={:?}",
            session.snapshot(),
            points()
        );
        let toggled = session.dispatch(&Command::SeekDetails {
            action: SeekDetailsAction::ToggleAbLoop {},
        });
        let DispatchResult::SeekDetails {
            result: SeekDetailsActionResult::AbLoopUpdated { ab_loop, .. },
        } = toggled
        else {
            panic!("expected a manual marker, got {toggled:?}");
        };
        assert!(
            ab_loop.a.is_some() && ab_loop.b.is_none(),
            "expected A only: {ab_loop:?}"
        );
        let rejected = start(generation, false);
        assert!(
            matches!(rejected, DispatchResult::Rejected { .. }),
            "manual marker overwritten: {rejected:?}"
        );
        assert_eq!(
            act(LyricsAction::EndPhrase { generation }),
            DispatchResult::NoOp {}
        );
        assert!(wait_for(|| points() == (ab_loop.a, None)));
        session.dispatch(&Command::SeekDetails {
            action: SeekDetailsAction::ClearAbLoop {},
        });
        assert!(wait_for(|| points() == (None, None)));
    };
    check_manual_marker("before rehearsal");
    assert_eq!(start(generation, false), DispatchResult::Applied {});
    let pass = || stage(&session).practice.and_then(|p| p.pass);
    assert_eq!(pass(), Some(1));
    assert!(wait_for(|| points() == (Some(0.2), Some(1.6))));
    assert_eq!(session.snapshot().status, Status::Paused);
    assert_eq!(
        act(LyricsAction::EndPhrase {
            generation: generation + 1
        }),
        DispatchResult::NoOp {}
    );
    assert_eq!(stage(&session).lines[0].text, "Sing again");
    assert!(matches!(
        session.dispatch(&Command::SetPaused { paused: false }),
        DispatchResult::Accepted { .. }
    ));
    assert!(
        wait_for(|| pass().is_some_and(|pass| pass >= 2)),
        "did not loop: {:?}, {:?}",
        session.snapshot(),
        stage(&session)
    );
    assert!(matches!(
        session.dispatch(&Command::SetPaused { paused: true }),
        DispatchResult::Accepted { .. }
    ));
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    let view = stage(&session);
    let practice = view.practice.unwrap();
    let faded = match practice.pass {
        Some(2) => "S••• a••••",
        Some(3..) => "•••• •••••",
        pass => panic!("expected a completed wrap, got {pass:?}"),
    };
    assert_eq!(view.lines[0].text, faded);
    assert_eq!(view.lines[1].text, "Answer");
    assert_eq!(practice.parts, [Some(Part::A), Some(Part::B)]);
    let QueryResult::LyricsLookup { lyrics } = session.query(&Query::LyricsLookup { at: None })
    else {
        panic!("expected plain lyrics");
    };
    assert!(lyrics.practice.is_none());
    assert_eq!(lyrics.lines[0].text, "Sing again");
    assert_eq!(
        act(LyricsAction::EndPhrase { generation }),
        DispatchResult::Applied {}
    );
    assert_eq!(pass(), None);
    assert!(wait_for(|| points() == (None, None)));
    // The standard A → B → Clear control still starts at A after an
    // explicit rehearsal range has been installed and cleared.
    check_manual_marker("after rehearsal");
}

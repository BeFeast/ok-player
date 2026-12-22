//! #1357: the timeline hover of a public YouTube stream shows its storyboard.
use super::*;
use crate::seek_details::PREVIEW_FRAME_BYTES;
use okp_core::seek_preview::{PreviewCapability, PreviewSource};

/// One 5×5 sheet of 160×90 cells, one cell per 10 s of a 120 s video.
const STORYBOARD_REPLY: &str = r#"printf '{"title":"Fixture YouTube","duration":120,"is_live":false,"requested_formats":[{"url":"http://127.0.0.1:9001/video.mp4","vcodec":"avc1","acodec":"none"},{"url":"http://127.0.0.1:9001/audio.m4a","vcodec":"none","acodec":"mp4a"}],"formats":[{"format_id":"sb0","protocol":"mhtml","width":160,"height":90,"columns":5,"rows":5,"fps":0.1,"fragments":[{"url":"https://i.ytimg.com/sb/fixture0001/storyboard3_L2/M0.jpg?sigh=x"}]}]}'"#;

const PAGE: &str = "https://www.youtube.com/watch?v=fixture0001";

type Decoded = Arc<Mutex<Vec<f64>>>;

fn playing_storyboard_session(tmp: &TestDir) -> (Session, Arc<FakeState>, Decoded) {
    let fake = write_fake_yt_dlp(tmp.path(), STORYBOARD_REPLY);
    let (session, engine) = fake_session();
    engine.report_loads.store(true, Ordering::SeqCst);
    let decoded: Decoded = Arc::default();
    let log = Arc::clone(&decoded);
    session.set_preview_source_decoder(move |source, time| {
        let PreviewSource::Storyboard { private, .. } = source else {
            return None;
        };
        assert!(!private, "a Private Session never decodes storyboard cells");
        lock(&log).push(time);
        Some(vec![9; PREVIEW_FRAME_BYTES])
    });
    assert_eq!(
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::Executable,
            executable: Some(fake),
            timeout_ms: Some(UNHURRIED_RESOLVE_MS),
        }),
        DispatchResult::Applied {}
    );
    assert!(matches!(
        session.dispatch(&open_url_cmd(PAGE)),
        DispatchResult::Accepted { .. }
    ));
    wait_for_resolved_open(&session, &engine, tmp.path());
    engine.publish_for_loads(
        |obs| {
            obs.playback.duration = Some(120.0);
            obs.playback.time_pos = Some(10.0);
        },
        vec![(
            MpvEvent::FileLoaded {
                video_dimensions: None,
            },
            Some(1),
        )],
    );
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    (session, engine, decoded)
}

fn capability(session: &Session) -> PreviewCapability {
    match session.query(&Query::SeekDetails {}) {
        QueryResult::SeekDetails { view } => view.preview_capability,
        other => panic!("expected SeekDetails, got {other:?}"),
    }
}

fn hover(session: &Session, fraction: f64) -> crate::seek_details::SeekPreviewView {
    match session.query(&Query::SeekPreview { fraction }) {
        QueryResult::SeekPreview { preview } => preview,
        other => panic!("expected SeekPreview, got {other:?}"),
    }
}

fn set_private(session: &Session, enabled: bool) {
    session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled },
    });
}

#[test]
fn a_public_youtube_stream_offers_storyboard_frames_on_timeline_hover() {
    let tmp = TestDir::new();
    let (session, _engine, decoded) = playing_storyboard_session(&tmp);
    assert_eq!(capability(&session), PreviewCapability::LocalThumbnail);

    // 0.52 × 120 s = 62.4 s: the cell starting at 60 s.
    assert!(wait_for(|| hover(&session, 0.52).thumbnail_ready));
    let view = hover(&session, 0.52);
    assert!(view.visible);
    assert_eq!(view.capability, PreviewCapability::LocalThumbnail);
    assert_eq!(view.thumbnail_time, Some(60.0));
    let key = view.thumbnail_key.unwrap();
    let mut frame = vec![0; PREVIEW_FRAME_BYTES];
    assert!(session.copy_preview_frame(&key, &mut frame));
    assert!(frame.iter().all(|byte| *byte == 9));
    // Another position in the same cell reuses the frame.
    let same = hover(&session, 0.58);
    assert_eq!(same.thumbnail_key.as_deref(), Some(key.as_str()));
    assert!(same.thumbnail_ready);
    assert_eq!(*lock(&decoded), [60.0]);
}

/// Storyboard sheets obey the chapter frame contract: nothing is requested or
/// shown during a Private Session, the queue playing then stays isolated after
/// it ends, and a new public open starts with an empty sheet cache.
#[test]
fn private_session_hides_storyboard_frames_and_a_new_public_open_fetches_afresh() {
    let tmp = TestDir::new();
    let (session, engine, decoded) = playing_storyboard_session(&tmp);
    assert!(wait_for(|| hover(&session, 0.52).thumbnail_ready));
    let public_key = hover(&session, 0.52).thumbnail_key.unwrap();

    set_private(&session, true);
    assert_eq!(capability(&session), PreviewCapability::TimeOnly);
    let private = hover(&session, 0.52);
    assert!(private.visible);
    assert_eq!(private.time_label, "01:02");
    assert!(private.thumbnail_key.is_none());
    let mut frame = vec![0; PREVIEW_FRAME_BYTES];
    assert!(!session.copy_preview_frame(&public_key, &mut frame));
    set_private(&session, false);
    assert_eq!(capability(&session), PreviewCapability::TimeOnly);
    assert!(hover(&session, 0.52).thumbnail_key.is_none());
    thread::sleep(Duration::from_millis(50));
    assert_eq!(lock(&decoded).len(), 1, "no request for the isolated queue");

    assert!(matches!(
        session.dispatch(&open_url_cmd(PAGE)),
        DispatchResult::Accepted { .. }
    ));
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
    engine.publish_for_loads(
        |obs| {
            obs.playback.duration = Some(120.0);
            obs.playback.time_pos = Some(10.0);
        },
        vec![(
            MpvEvent::FileLoaded {
                video_dimensions: None,
            },
            Some(2),
        )],
    );
    assert!(wait_for(
        || capability(&session) == PreviewCapability::LocalThumbnail
    ));
    assert!(wait_for(|| hover(&session, 0.52).thumbnail_ready));
    assert_ne!(hover(&session, 0.52).thumbnail_key.unwrap(), public_key);
    assert_eq!(lock(&decoded).len(), 2);
}

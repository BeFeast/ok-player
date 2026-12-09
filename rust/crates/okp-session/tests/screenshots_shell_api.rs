//! `SessionScreenshots` driven the way a shell with its own engine drives it (Linux GTK,
//! #993): the shell starts a capture, sends `screenshot-raw` when the coordinator asks,
//! routes the engine's reply back and presents the events. No session engine involved.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use okp_core::screenshot::{SavedCaptureContext, ScreenshotMode};
use okp_core::settings::ScreenshotFormat;
use okp_mpv::RawScreenshot;
use okp_session::screenshots::{ScreenshotEvent, SessionScreenshots};
use okp_test_fixtures::unique_temp_dir;

const CONTEXT: SavedCaptureContext = SavedCaptureContext {
    source_generation: 3,
    seek_generation: 1,
    position: Some(12.0),
};

fn frame() -> RawScreenshot {
    // 4x2 bgr0 with a padded stride, as libmpv may deliver it.
    let stride = 4 * 4 + 8;
    let mut bgr0 = vec![0_u8; stride * 2];
    for pixel in bgr0.chunks_mut(4) {
        pixel.copy_from_slice(&[0x40, 0x80, 0xC0, 0]);
    }
    RawScreenshot {
        width: 4,
        height: 2,
        stride,
        bgr0,
    }
}

/// Poll like the shell's tick until an event arrives; record every `screenshot-raw` sent.
fn poll_until(
    shots: &mut SessionScreenshots,
    sent: &mut Vec<(bool, u64)>,
    context: Option<SavedCaptureContext>,
) -> Vec<ScreenshotEvent> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let events = shots.poll_with(
            &mut |include_subtitles, request_id| {
                sent.push((include_subtitles, request_id));
                Ok(())
            },
            context,
        );
        if !events.is_empty() || Instant::now() > deadline {
            return events;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
        .unwrap_or_default()
}

#[test]
fn a_saved_capture_is_encoded_and_published_by_the_session() {
    let root = unique_temp_dir("okp-shots-shell-saved");
    let out = root.path().join("Pictures");
    let mut shots = SessionScreenshots::new(Arc::new(|| {}), Some(root.path().join("staging")));
    let mut sent = Vec::new();

    let id = shots.start_saved(
        out.clone(),
        Some(PathBuf::from("/media/Film Night.mkv")),
        CONTEXT,
        ScreenshotFormat::Png,
        ScreenshotMode::WithSubtitles,
    );
    let events = poll_until(&mut shots, &mut sent, Some(CONTEXT));
    assert_eq!(
        events,
        [ScreenshotEvent::CaptureDispatched { request_id: id }]
    );
    assert_eq!(sent, [(true, id)], "subtitles were asked for");

    assert_eq!(
        shots.handle_raw_screenshot_reply(id, frame(), Some(CONTEXT)),
        Some(None),
        "encoding goes off the shell's thread"
    );
    let events = poll_until(&mut shots, &mut sent, Some(CONTEXT));
    let [
        ScreenshotEvent::Saved {
            request_id, path, ..
        },
    ] = events.as_slice()
    else {
        panic!("expected one saved event, got {events:?}");
    };
    assert_eq!(*request_id, id);
    let saved = PathBuf::from(path);
    assert_eq!(saved.parent(), Some(out.as_path()));
    assert!(
        saved
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("Film Night"),
        "{saved:?}"
    );
    let bytes = fs::read(&saved).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(files_in(&out), [saved], "exactly one published file");
    assert!(
        shots
            .handle_raw_screenshot_reply(id, frame(), Some(CONTEXT))
            .is_none(),
        "a reply is consumed once"
    );
}

#[test]
fn a_stale_frame_is_canceled_and_nothing_is_written() {
    let root = unique_temp_dir("okp-shots-shell-stale");
    let out = root.path().join("Pictures");
    let mut shots = SessionScreenshots::new(Arc::new(|| {}), Some(root.path().join("staging")));
    let mut sent = Vec::new();
    let id = shots.start_saved(
        out.clone(),
        None,
        CONTEXT,
        ScreenshotFormat::Png,
        ScreenshotMode::Clean,
    );
    let seeked = SavedCaptureContext {
        seek_generation: 2,
        ..CONTEXT
    };
    let events = poll_until(&mut shots, &mut sent, Some(seeked));
    assert!(
        matches!(events.as_slice(), [ScreenshotEvent::Canceled { request_id, .. }] if *request_id == id),
        "{events:?}"
    );
    assert!(sent.is_empty(), "a stale capture never reaches the engine");
    assert!(files_in(&out).is_empty());
}

#[test]
fn a_clipboard_frame_is_staged_for_the_shell_and_removed_once_consumed() {
    let root = unique_temp_dir("okp-shots-shell-clipboard");
    let mut shots = SessionScreenshots::new(Arc::new(|| {}), Some(root.path().join("staging")));
    let mut sent = Vec::new();
    let id = shots.start_clipboard(CONTEXT);
    poll_until(&mut shots, &mut sent, Some(CONTEXT));
    assert_eq!(sent, [(false, id)], "the clipboard frame is clean");
    assert_eq!(
        shots.handle_raw_screenshot_reply(id, frame(), Some(CONTEXT)),
        Some(None)
    );
    let events = poll_until(&mut shots, &mut sent, Some(CONTEXT));
    let [
        ScreenshotEvent::ClipboardReady {
            request_id, path, ..
        },
    ] = events.as_slice()
    else {
        panic!("expected the clipboard frame, got {events:?}");
    };
    assert_eq!(*request_id, id);
    let staged = PathBuf::from(path);
    assert_eq!(&fs::read(&staged).unwrap()[..4], b"\x89PNG");
    assert!(shots.consume_clipboard(id));
    assert!(!staged.exists(), "consumed frames leave no staging file");
    assert!(!shots.consume_clipboard(id));
}

#[test]
fn an_engine_error_fails_explicitly_and_foreign_replies_are_left_to_the_shell() {
    let root = unique_temp_dir("okp-shots-shell-error");
    let out = root.path().join("Pictures");
    let mut shots = SessionScreenshots::new(Arc::new(|| {}), Some(root.path().join("staging")));
    let mut sent = Vec::new();
    let id = shots.start_saved(
        out.clone(),
        None,
        CONTEXT,
        ScreenshotFormat::Png,
        ScreenshotMode::Clean,
    );
    poll_until(&mut shots, &mut sent, Some(CONTEXT));
    let Some(Some(ScreenshotEvent::Failed {
        request_id,
        message,
    })) = shots.handle_command_reply(id, -12, Some(CONTEXT))
    else {
        panic!("an engine error must fail the capture");
    };
    assert_eq!(request_id, id);
    assert!(message.starts_with("Screenshot failed: "), "{message}");
    assert!(files_in(&out).is_empty());

    assert_eq!(shots.handle_command_reply(7, 0, Some(CONTEXT)), None);
    assert_eq!(
        shots.handle_raw_screenshot_reply(7, frame(), Some(CONTEXT)),
        None
    );

    // An engine that refuses the command fails the capture at once.
    let refused = shots.start_clipboard(CONTEXT);
    let events = loop {
        let events = shots.poll_with(&mut |_, _| Err("media closed".to_owned()), Some(CONTEXT));
        if !events.is_empty() {
            break events;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        matches!(events.as_slice(), [ScreenshotEvent::Failed { request_id, .. }] if *request_id == refused),
        "{events:?}"
    );
}

/// A save folder whose name is not valid UTF-8 (#1052): the event still names the exact
/// published file, so the shell's reveal opens it; the lossy string alone names nothing.
// Linux only: macOS file systems refuse a name that is not valid UTF-8.
#[cfg(target_os = "linux")]
#[test]
fn a_saved_capture_in_a_non_utf8_folder_keeps_its_exact_path() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let root = unique_temp_dir("okp-shots-shell-non-utf8");
    let out = root.path().join(OsStr::from_bytes(b"Bilder-\xe9t\xe9"));
    let mut shots = SessionScreenshots::new(Arc::new(|| {}), Some(root.path().join("staging")));
    let mut sent = Vec::new();
    let id = shots.start_saved(
        out.clone(),
        Some(PathBuf::from("/media/Film Night.mkv")),
        CONTEXT,
        ScreenshotFormat::Png,
        ScreenshotMode::WithSubtitles,
    );
    let _ = poll_until(&mut shots, &mut sent, Some(CONTEXT));
    assert_eq!(
        shots.handle_raw_screenshot_reply(id, frame(), Some(CONTEXT)),
        Some(None)
    );
    let events = poll_until(&mut shots, &mut sent, Some(CONTEXT));
    let [event @ ScreenshotEvent::Saved { path, .. }] = events.as_slice() else {
        panic!("expected one saved event, got {events:?}");
    };
    let published = files_in(&out);
    assert_eq!(published.len(), 1, "exactly one published file");
    assert_eq!(event.file_path().as_ref(), Some(&published[0]));
    assert!(
        !Path::new(path).exists(),
        "the lossy display string names a file that does not exist"
    );

    // The exact path survives the JSON wire the macOS shell reads.
    let wire: ScreenshotEvent =
        serde_json::from_str(&serde_json::to_string(event).unwrap()).unwrap();
    assert_eq!(wire.file_path().as_ref(), Some(&published[0]));
}

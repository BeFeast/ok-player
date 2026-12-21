//! `SessionLyrics` driven the way a shell with its own engine drives it (Linux GTK, #993):
//! the shell reports what it plays, drains finished loads on its own tick and renders
//! the projected view. Real sidecar files on disk, the real loader, no session engine.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use okp_session::lyrics::{LyricsState, LyricsView, SessionLyrics};
use okp_session::protocol::{AudioMetadata, MediaSource};
use okp_test_fixtures::unique_temp_dir;

fn local(path: &Path) -> MediaSource {
    MediaSource::local(path)
}

fn tags() -> AudioMetadata {
    AudioMetadata {
        title: Some("Neon Skyline".to_owned()),
        artist: Some("The Wander Club".to_owned()),
        album: None,
    }
}

/// Observe `source` and poll until its load has finished, as the shell's tick does.
fn settle(lyrics: &mut SessionLyrics, source: &MediaSource, position: f64) -> LyricsView {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        lyrics.poll();
        lyrics.observe(Some(source), Some(&tags()), Some(60.0), false);
        let view = lyrics.view(Some(position));
        if view.state != LyricsState::Loading || Instant::now() > deadline {
            return view;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_shell_loads_sidecar_lyrics_off_thread_and_projects_the_active_line() {
    let dir = unique_temp_dir("okp-lyrics-shell");
    let song = dir.path().join("song.mp3");
    fs::write(&song, b"not decoded here").unwrap();
    fs::write(
        dir.path().join("song.lrc"),
        "[00:00.00]City lights blur into the rain\n[00:05.40]\n[00:11.20]We were chasing something bright\n",
    )
    .unwrap();
    let mut lyrics = SessionLyrics::new(Arc::new(|| {}), None, None);
    let source = local(&song);

    assert!(lyrics.observe(Some(&source), Some(&tags()), Some(60.0), false));
    assert_eq!(
        lyrics.view(Some(0.0)).state,
        LyricsState::Loading,
        "the sidecar is read off the shell's thread"
    );

    let view = settle(&mut lyrics, &source, 6.0);
    assert_eq!(view.state, LyricsState::Synced);
    assert_eq!(view.source.as_ref(), Some(&source));
    assert_eq!(view.header, "LYRICS");
    let texts: Vec<_> = view.lines.iter().map(|line| line.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "City lights blur into the rain",
            "♪",
            "We were chasing something bright"
        ]
    );
    assert!(view.lines[1].is_gap);
    assert_eq!(view.lines[2].time_seconds, 11.2);
    assert_eq!(view.active_index, Some(1));
    assert_eq!(lyrics.view(Some(12.0)).active_index, Some(2));

    // The shell stops playing audio: nothing stale stays on screen.
    assert!(lyrics.observe(None, None, None, false));
    let idle = lyrics.view(Some(12.0));
    assert_eq!(idle.state, LyricsState::Unavailable);
    assert!(idle.lines.is_empty() && idle.source.is_none());
}

#[test]
fn enhanced_sidecar_projects_only_nearby_words_and_clears_after_track_change() {
    let dir = unique_temp_dir("okp-stage");
    let song = dir.path().join("stage.mp3");
    fs::write(&song, b"audio").unwrap();
    fs::write(
        song.with_extension("lrc"),
        "[00:01]<00:01>hello <00:01.08>hello <00:02>\n[00:04]next",
    )
    .unwrap();
    let mut lyrics = SessionLyrics::new(Arc::new(|| {}), None, None);
    let source = local(&song);
    let legacy = settle(&mut lyrics, &source, 1.0);
    let view = lyrics.stage_view(Some(1.0));
    assert_eq!(view.lines, legacy.lines);
    assert_eq!(view.stage.len(), 2);
    assert_eq!(view.stage[1].word.unwrap().location, 6);
    assert_eq!(
        lyrics.stage_view(Some(1.09)).stage[0].word,
        view.stage[1].word
    );
    assert!(lyrics.stage_view(Some(2.0)).stage.is_empty());
    assert_eq!(lyrics.stage_view(Some(1.0)).stage, view.stage);
    lyrics.observe(None, None, None, false);
    assert!(lyrics.stage_view(Some(1.0)).stage.is_empty());
}

#[test]
fn a_track_switch_never_shows_the_previous_sheet_and_plain_or_missing_sheets_say_so() {
    let dir = unique_temp_dir("okp-lyrics-shell-switch");
    let first = dir.path().join("first.flac");
    let plain = dir.path().join("plain.flac");
    let missing = dir.path().join("missing.flac");
    for path in [&first, &plain, &missing] {
        fs::write(path, b"audio").unwrap();
    }
    fs::write(dir.path().join("first.lrc"), "[00:01.00]First sheet\n").unwrap();
    fs::write(dir.path().join("plain.lrc"), "Line one\nLine two\n").unwrap();
    let mut lyrics = SessionLyrics::new(Arc::new(|| {}), None, None);

    let view = settle(&mut lyrics, &local(&first), 2.0);
    assert_eq!(view.state, LyricsState::Synced);
    let generation = view.generation;

    lyrics.observe(Some(&local(&plain)), Some(&tags()), Some(60.0), false);
    let switching = lyrics.view(Some(2.0));
    assert!(switching.generation > generation);
    assert!(
        switching.lines.is_empty(),
        "the first track's lines never follow a switch"
    );
    let view = settle(&mut lyrics, &local(&plain), 2.0);
    assert_eq!(view.state, LyricsState::Plain);
    assert_eq!(view.header, "LYRICS · NOT SYNCED");
    assert_eq!(view.active_index, None, "plain lyrics have no active line");
    assert_eq!(view.lines.len(), 2);

    let view = settle(&mut lyrics, &local(&missing), 2.0);
    assert_eq!(view.state, LyricsState::Missing);
    assert_eq!(
        view.message.as_deref(),
        Some("No lyrics found for this track")
    );
    assert!(view.lines.is_empty());
}

/// A track in a folder whose name is not valid UTF-8 (#1052): the shell plays it from
/// its exact bytes, and the session finds the sidecar next to that same file.
// Linux only: macOS file systems refuse a name that is not valid UTF-8.
#[cfg(target_os = "linux")]
#[test]
fn a_sidecar_next_to_a_non_utf8_path_is_found() {
    use okp_session::protocol::SourceKind;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let dir = unique_temp_dir("okp-lyrics-shell-non-utf8");
    let folder = dir.path().join(OsStr::from_bytes(b"caf\xe9"));
    fs::create_dir(&folder).unwrap();
    let song = folder.join("song.flac");
    fs::write(&song, b"audio").unwrap();
    fs::write(
        folder.join("song.lrc"),
        "[00:01.00]Found next to the real file\n",
    )
    .unwrap();

    let source = MediaSource::local(&song);
    assert!(
        source.path_bytes.is_some(),
        "the exact bytes travel with the source"
    );
    assert_eq!(source.local_path().as_deref(), Some(song.as_path()));
    let wire: MediaSource = serde_json::from_str(&serde_json::to_string(&source).unwrap()).unwrap();
    assert_eq!(wire, source, "the exact path survives the JSON wire");

    let mut lyrics = SessionLyrics::new(Arc::new(|| {}), None, None);
    let view = settle(&mut lyrics, &source, 2.0);
    assert_eq!(view.state, LyricsState::Synced);
    assert_eq!(view.lines[0].text, "Found next to the real file");

    // Negative control: the lossy string alone points next to a file that does not
    // exist, which is what the shell used to hand over.
    let lossy = MediaSource {
        kind: SourceKind::Local,
        location: song.to_string_lossy().into_owned(),
        path_bytes: None,
    };
    let mut lyrics = SessionLyrics::new(Arc::new(|| {}), None, None);
    assert_eq!(settle(&mut lyrics, &lossy, 2.0).state, LyricsState::Missing);
}

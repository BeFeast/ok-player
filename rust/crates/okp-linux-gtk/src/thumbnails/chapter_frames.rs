//! A chapter panel owns one cancellable worker for the current stream. The
//! existing chapter rows are updated in place as the storyboard arrives and
//! again when a matching Replay Cache download finishes. No URL frames touch
//! the thumbnail cache on disk.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use gtk::{gdk, glib, prelude::*};
use okp_core::network_media::MediaLoadState;
use okp_core::youtube_access::youtube_video_id;
use okp_core::youtube_storyboard::{MAX_FRAMES, Storyboard, replay_samples};
use okp_mpv::{MARKER_THUMB_HEIGHT, MARKER_THUMB_WIDTH, Mpv, decode_frame_at};

use super::chapter_time_key;
use crate::{Controls, PlayerState, SidePanelMode, SidePanelSnapshot, configured_url_load_options};

#[derive(Default)]
pub(crate) struct ChapterFrames {
    job: Option<Job>,
    rows: HashMap<i64, PreviewRow>,
}

#[derive(Default)]
struct PreviewRow {
    texture: Option<gdk::Texture>,
    picture: glib::WeakRef<gtk::Picture>,
}

#[derive(PartialEq)]
enum Source {
    Storyboard(String),
    Replay(PathBuf, Vec<(f64, f64)>),
}

struct Job {
    source: Source,
    stop: Arc<AtomicBool>,
    receive: mpsc::Receiver<(i64, Frame)>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

enum Frame {
    Jpeg(Vec<u8>),
    Bgrx(Vec<u8>),
}

impl Frame {
    fn texture(self) -> Option<gdk::Texture> {
        match self {
            Self::Jpeg(bytes) => gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok(),
            Self::Bgrx(mut pixels) => {
                // The marker decoder normalizes native 0RGB to BGRx on both
                // endiannesses. The unused byte is not an alpha channel.
                for pixel in pixels.as_chunks_mut::<4>().0 {
                    pixel[3] = u8::MAX;
                }
                Some(
                    gdk::MemoryTexture::new(
                        MARKER_THUMB_WIDTH as i32,
                        MARKER_THUMB_HEIGHT as i32,
                        gdk::MemoryFormat::B8g8r8a8Premultiplied,
                        &glib::Bytes::from_owned(pixels),
                        MARKER_THUMB_WIDTH * 4,
                    )
                    .upcast(),
                )
            }
        }
    }
}

fn wait_for_metadata(
    metadata: mpsc::Receiver<Option<String>>,
    cancelled: &AtomicBool,
    timeout: Duration,
) -> Option<String> {
    // The event pump can still own the sender after Chapters closes.
    // Bound cancellation latency without renewing the overall timeout.
    let started = Instant::now();
    while !cancelled.load(Ordering::Acquire) {
        let remaining = timeout.checked_sub(started.elapsed())?;
        match metadata.recv_timeout(remaining.min(Duration::from_millis(50))) {
            Ok(reply) => return reply.filter(|_| !cancelled.load(Ordering::Acquire)),
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
        }
    }
    None
}

impl Job {
    fn start(source: Source, mpv: Option<&Mpv>) -> Self {
        let (send, receive) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&stop);
        let publish = move |time: f64, frame| {
            let _ = send.send((chapter_time_key(time), frame));
        };
        let worker = std::thread::Builder::new().name("okp-panel-previews".to_owned());
        match &source {
            Source::Replay(path, samples) => {
                let path = path.clone();
                let samples = samples.clone();
                let _ = worker.spawn(move || {
                    for (time, sample) in samples {
                        if cancelled.load(Ordering::Acquire) {
                            break;
                        }
                        if let Some(pixels) = decode_frame_at(&path, sample)
                            && !cancelled.load(Ordering::Acquire)
                        {
                            publish(time, Frame::Bgrx(pixels));
                        }
                    }
                });
            }
            Source::Storyboard(page) => {
                let page = page.clone();
                if let Some(metadata) = mpv.and_then(Mpv::request_ytdl_json) {
                    let _ = worker.spawn(move || {
                        let active = || !cancelled.load(Ordering::Acquire);
                        let board =
                            wait_for_metadata(metadata, &cancelled, Duration::from_secs(10))
                                .and_then(|raw| Storyboard::from_mpv_hook(&page, &raw));
                        if let Some(board) = board {
                            board.fetch_jpegs(active, |frames| {
                                for (time, image) in frames {
                                    publish(time, Frame::Jpeg(image));
                                }
                            });
                        }
                    });
                }
            }
        }
        Self {
            source,
            stop,
            receive,
        }
    }
}

impl ChapterFrames {
    // mpv can replace the chapter list without changing the playing URL.
    // Reserve a slot before the row is mounted so early replies are usable.
    fn set_chapters(&mut self, chapters: &[okp_mpv::Chapter]) {
        let keys: HashSet<_> = chapters
            .iter()
            .take(MAX_FRAMES)
            .map(|chapter| chapter_time_key(chapter.time))
            .collect();
        self.rows.retain(|key, _| keys.contains(key));
        if self.rows.len() < keys.len() {
            // An existing storyboard job might already have passed the new
            // timestamps. A title change alone needs no new request.
            self.job = None;
            for key in keys {
                self.rows.entry(key).or_default();
            }
        }
    }

    /// Retain weak picture bindings through a Private Session toggle. If the
    /// same list stays on screen it can fill again after leaving private mode.
    pub(crate) fn clear(&mut self) {
        self.job = None;
        for row in self.rows.values_mut() {
            if row.texture.take().is_some()
                && let Some(picture) = row.picture.upgrade()
            {
                picture.set_paintable(None::<&gdk::Texture>);
                picture.set_visible(false);
            }
        }
    }

    fn update(&mut self, source: Source, mpv: Option<&Mpv>) {
        if self.job.as_ref().is_none_or(|job| job.source != source) {
            // Drop the old receiver before starting a new worker. A late
            // network response cannot overwrite a frame from a replay.
            self.job = None;
            self.job = Some(Job::start(source, mpv));
        }
        if let Some(job) = self.job.as_ref() {
            for (key, frame) in job.receive.try_iter() {
                if let Some(row) = self.rows.get_mut(&key)
                    && let Some(texture) = frame.texture()
                {
                    if let Some(picture) = row.picture.upgrade() {
                        picture.set_paintable(Some(&texture));
                        picture.set_visible(true);
                    }
                    if std::env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                        eprintln!("interaction: chapter-frame-ms={key}");
                    }
                    row.texture = Some(texture);
                }
            }
        }
    }
}

pub(crate) fn bind_chapter_picture(
    state: &Rc<RefCell<PlayerState>>,
    time: f64,
    picture: &gtk::Picture,
) {
    let frames = &mut state.borrow_mut().chapter_frames;
    if let Some(row) = frames.rows.get_mut(&chapter_time_key(time)) {
        picture.set_paintable(row.texture.as_ref());
        picture.set_visible(row.texture.is_some());
        row.picture = picture.downgrade();
    }
}

fn frame_source(state: &PlayerState, snapshot: &SidePanelSnapshot) -> Option<Source> {
    if state.private_session
        || state.media_load_state != MediaLoadState::Playing
        || snapshot.chapters.is_empty()
        || !snapshot.has_media
    {
        return None;
    }
    let page = snapshot.current_url.as_deref()?;
    if state.current_url.as_deref() != Some(page) {
        return None;
    }
    if state.settings.replay_cache_enabled() {
        let options = configured_url_load_options(&state.settings, page);
        if let Some(path) = state.replay_cache.preview_path(page, options.ytdl_format()) {
            let starts: Vec<_> = snapshot.chapters.iter().map(|ch| ch.time).collect();
            return Some(Source::Replay(
                path,
                replay_samples(&starts, snapshot.duration),
            ));
        }
    }
    youtube_video_id(page).map(|_| Source::Storyboard(page.to_owned()))
}

pub(crate) fn sync_chapter_frames(
    controls: &Controls,
    state: &Rc<RefCell<PlayerState>>,
    snapshot: &SidePanelSnapshot,
) {
    let state = &mut *state.borrow_mut();
    if state.chapters_snapshot != snapshot.chapters {
        if snapshot.current_url.is_some() {
            state.chapter_frames.set_chapters(&snapshot.chapters);
        }
        state.chapters_snapshot.clone_from(&snapshot.chapters);
    }
    if !controls.side_panel_user_visible.get()
        || controls.side_panel_mode.get() != SidePanelMode::Chapters
    {
        state.chapter_frames.job = None;
        return;
    }
    match frame_source(state, snapshot) {
        Some(source) => state.chapter_frames.update(source, state.mpv.as_ref()),
        None => state.chapter_frames.clear(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_mpv::Chapter;

    const PAGE: &str = "https://youtu.be/0123456789a";

    fn playing() -> (PlayerState, SidePanelSnapshot) {
        let state = PlayerState {
            current_url: Some(PAGE.to_owned()),
            media_load_state: MediaLoadState::Playing,
            ..PlayerState::default()
        };
        let snapshot = SidePanelSnapshot {
            has_media: true,
            current_url: state.current_url.clone(),
            chapters: vec![
                Chapter {
                    index: 0,
                    time: 0.0,
                    title: None,
                },
                Chapter {
                    index: 1,
                    time: 2.0,
                    title: None,
                },
            ],
            duration: Some(4.0),
            ..SidePanelSnapshot::default()
        };
        (state, snapshot)
    }

    #[test]
    fn closing_the_panel_releases_a_pending_metadata_request_while_the_pump_is_busy() {
        let (pump, metadata) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let job = Job {
            source: Source::Storyboard(PAGE.to_owned()),
            stop: Arc::clone(&stop),
            receive: mpsc::channel().1,
        };
        let worker = std::thread::spawn(move || {
            ready.send(()).unwrap();
            let reply = wait_for_metadata(metadata, &stop, Duration::from_secs(10));
            let _ = finished.send(reply);
        });
        started.recv().unwrap();
        drop(job);
        assert_eq!(
            result.recv_timeout(Duration::from_secs(2)),
            Ok(None),
            "closing Chapters must release the worker before the metadata timeout"
        );
        assert!(pump.send(Some("late reply".to_owned())).is_err());
        worker.join().unwrap();
    }

    #[test]
    fn metadata_wait_accepts_active_replies_and_rejects_late_or_disconnected_ones() {
        let stop = AtomicBool::new(false);
        let (pump, metadata) = mpsc::channel();
        pump.send(Some("response".to_owned())).unwrap();
        assert_eq!(
            wait_for_metadata(metadata, &stop, Duration::from_secs(1)).as_deref(),
            Some("response")
        );
        let (pump, metadata) = mpsc::channel();
        drop(pump);
        assert_eq!(
            wait_for_metadata(metadata, &stop, Duration::from_secs(1)),
            None
        );
        let (pump, metadata) = mpsc::channel();
        pump.send(Some("late reply".to_owned())).unwrap();
        stop.store(true, Ordering::Release);
        assert_eq!(
            wait_for_metadata(metadata, &stop, Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn a_silent_pump_does_not_renew_the_overall_metadata_timeout() {
        let (pump, metadata) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        let timeout = Duration::from_millis(125);
        let worker = std::thread::spawn(move || {
            let started = Instant::now();
            let reply = wait_for_metadata(metadata, &AtomicBool::new(false), timeout);
            assert!(started.elapsed() >= timeout);
            let _ = finished.send(reply);
        });
        assert_eq!(result.recv_timeout(Duration::from_secs(2)), Ok(None));
        assert!(pump.send(None).is_err());
        worker.join().unwrap();
    }

    #[test]
    fn private_mode_cancels_inflight_sheets_and_source_changes_reject_late_frames() {
        let (mut state, snapshot) = playing();
        state.settings.set_replay_cache_enabled(false);
        let source = frame_source(&state, &snapshot).unwrap();
        assert!(matches!(&source, Source::Storyboard(page) if page == PAGE));
        let (send, receive) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        state.chapter_frames.job = Some(Job {
            source,
            stop: Arc::clone(&stop),
            receive,
        });

        crate::set_private_session(&mut state, true);
        assert!(stop.load(Ordering::Acquire));
        assert!(send.send((0, Frame::Jpeg(vec![1]))).is_err());
        assert!(frame_source(&state, &snapshot).is_none());
        crate::set_private_session(&mut state, false);
        assert!(frame_source(&state, &snapshot).is_some());

        state.current_url = Some("https://youtu.be/1123456789a".to_owned());
        assert!(frame_source(&state, &snapshot).is_none());
        state.current_url = snapshot.current_url.clone();
        state.media_load_state = MediaLoadState::Loading;
        assert!(frame_source(&state, &snapshot).is_none());
        state.media_load_state = MediaLoadState::Failed;
        assert!(frame_source(&state, &snapshot).is_none());
    }

    #[test]
    fn chapter_preview_slots_are_bounded_even_when_the_list_keeps_changing() {
        let mut frames = ChapterFrames::default();
        for offset in 0..10 {
            let chapters: Vec<_> = (0..500)
                .map(|index| Chapter {
                    index,
                    time: (index + offset) as f64,
                    title: None,
                })
                .collect();
            frames.set_chapters(&chapters);
            assert_eq!(frames.rows.len(), MAX_FRAMES);
            assert!(frames.rows.contains_key(&chapter_time_key(offset as f64)));
            assert!(!frames.rows.contains_key(&chapter_time_key(499.0)));
        }
    }

    #[test]
    #[ignore = "requires GTK display"]
    fn changing_chapter_lists_releases_obsolete_textures_and_rejects_late_frames() {
        crate::tests::on_gtk_thread(|| {
            let (mut player, mut snapshot) = playing();
            player.settings.set_replay_cache_enabled(false);
            snapshot.chapters.push(Chapter {
                index: 2,
                time: 3.0,
                title: None,
            });
            let state = Rc::new(RefCell::new(player));
            let window = gtk::ApplicationWindow::builder().decorated(false).build();
            let controls = crate::build_controls(
                &window,
                Rc::new(RefCell::new(None)),
                Rc::clone(&state),
                Rc::new(std::cell::Cell::new(false)),
                Rc::new(std::cell::Cell::new(false)),
                Rc::new(crate::StatusToast::new()),
                Rc::new(crate::ChromeVisibility::new()),
            );
            controls.side_panel_user_visible.set(true);
            controls.side_panel_mode.set(SidePanelMode::Chapters);
            sync_chapter_frames(&controls, &state, &snapshot);
            let (send, receive) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            state.borrow_mut().chapter_frames.job = Some(Job {
                source: Source::Storyboard(PAGE.to_owned()),
                stop: Arc::clone(&stop),
                receive,
            });
            let publish = |time| {
                let pixels = vec![90; MARKER_THUMB_WIDTH * MARKER_THUMB_HEIGHT * 4];
                send.send((chapter_time_key(time), Frame::Bgrx(pixels)))
                    .unwrap();
            };
            let bind = |time| {
                let picture = gtk::Picture::new();
                bind_chapter_picture(&state, time, &picture);
                picture
            };
            publish(0.0);
            publish(2.0);
            sync_chapter_frames(&controls, &state, &snapshot);
            let first = bind(0.0);
            let removed = bind(2.0);
            let old = removed.paintable().unwrap().downgrade();
            drop(removed);
            let chapter = snapshot.chapters.remove(1);
            sync_chapter_frames(&controls, &state, &snapshot);
            assert!(
                old.upgrade().is_none(),
                "removed chapter still holds its texture"
            );
            assert!(first.paintable().is_some());
            let replacement = bind(3.0);
            publish(2.0);
            publish(3.0);
            sync_chapter_frames(&controls, &state, &snapshot);
            assert!(replacement.paintable().is_some());
            assert!(bind(2.0).paintable().is_none(), "late image was retained");
            snapshot.chapters.insert(1, chapter);
            sync_chapter_frames(&controls, &state, &snapshot);
            assert!(stop.load(Ordering::Acquire), "requery newly added times");
            assert!(bind(2.0).paintable().is_none());
            state.borrow_mut().chapter_frames.clear();
            assert!(!first.is_visible() && !replacement.is_visible());
            window.close();
        });
    }

    #[test]
    fn completed_replay_yields_two_distinct_frames_without_creating_disk_thumbnails() {
        let dir = tempfile::tempdir().unwrap();
        check_replay_frames(dir.path());
    }

    #[cfg(unix)]
    #[test]
    fn replay_frames_preserve_non_utf8_cache_directory_bytes() {
        use std::os::unix::ffi::OsStrExt;

        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(std::ffi::OsStr::from_bytes(b"cache-\xff"));
        std::fs::create_dir(&dir).unwrap();
        check_replay_frames(&dir);
    }

    fn check_replay_frames(dir: &std::path::Path) {
        let path = dir.join("replay.y4m");
        let mut bytes = b"YUV4MPEG2 W64 H36 F10:1 Ip A1:1 C420jpeg\n".to_vec();
        for index in 0..40 {
            let luma = match index {
                0..8 => 16,
                8..20 => 100,
                _ => 210,
            };
            bytes.extend(b"FRAME\n");
            bytes.extend([luma; 64 * 36]);
            bytes.extend([128; 64 * 36 / 2]);
        }
        std::fs::write(&path, bytes).unwrap();
        let samples = replay_samples(&[0.0, 2.0], Some(4.0));
        let job = Job::start(Source::Replay(path.clone(), samples.clone()), None);
        let frame = |time| {
            let (key, frame) = job.receive.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(key, time);
            let Frame::Bgrx(pixels) = frame else {
                panic!("expected replay pixels")
            };
            pixels
        };
        let first = frame(0);
        let second = frame(2000);
        assert_ne!(first, second);
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);
        std::fs::remove_file(&path).unwrap();
        let evicted = Job::start(Source::Replay(path, samples), None);
        assert!(matches!(
            evicted.receive.recv_timeout(Duration::from_secs(3)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }
}

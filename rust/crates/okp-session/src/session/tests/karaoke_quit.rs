//! The player quits while the service still works on a song (#1685).
use super::*;
use crate::karaoke::{KaraokeAction, KaraokeRunner, KaraokeState, SessionKaraoke};
use okp_core::karaoke::{
    KaraokeConnection, KaraokeFailure, KaraokeJobRequest, KaraokeProgress, KaraokeServiceConfig,
    KaraokeStems,
};
use std::fs;
use std::sync::mpsc;

/// A job that never ends by itself. Once it is cancelled it says what is on disk by then, and tells
/// its service for as long as `tells` says.
struct Endless {
    root: PathBuf,
    /// When it was cancelled, and then what was saved by then.
    noticed: Mutex<mpsc::Sender<Instant>>,
    cancelled: Mutex<mpsc::Sender<String>>,
    tells: Duration,
}

impl KaraokeRunner for Endless {
    fn run(
        &self,
        _request: &KaraokeJobRequest<'_>,
        cancel: &AtomicBool,
        progress: &dyn Fn(KaraokeProgress),
    ) -> Result<KaraokeStems, KaraokeFailure> {
        progress(KaraokeProgress::Uploading { sent: 1, total: 4 });
        while !cancel.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(5));
        }
        let _ = lock(&self.noticed).send(Instant::now());
        let saved = fs::read_dir(self.root.join("data"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|file| fs::read_to_string(file.path()).ok())
            .collect();
        thread::sleep(self.tells);
        let _ = lock(&self.cancelled).send(saved);
        Err(KaraokeFailure::Cancelled)
    }

    fn check(&self, _: &KaraokeServiceConfig, _: &AtomicBool) -> KaraokeConnection {
        KaraokeConnection::NotSetUp
    }
}

type Says = (mpsc::Receiver<Instant>, mpsc::Receiver<String>);

/// A session that plays a song at 123.5 s, and what its karaoke says.
fn playing(root: &Path, tells: Duration) -> (Session, Says) {
    let song = root.join("song.mp3");
    fs::write(&song, b"audio").unwrap();
    let engine = Arc::new(FakeState::default());
    let session = Session::start_with_cache(
        Box::new(FakeEngine(Arc::clone(&engine))),
        SessionHistory::open(&root.join("data")),
        Some(SettingsStore::open_at(root.join("settings.json"))),
        Some(root.join("cache")),
    );
    session.set_quit_save_timeout(WAIT_LIMIT);
    let (notices, noticed) = mpsc::channel();
    let (cancelled, says) = mpsc::channel();
    lock(&session.shared.state).karaoke = SessionKaraoke::with_runner(
        Arc::new(|| {}),
        Some(root.join("cache")),
        KaraokeServiceConfig::new(Some("http://127.0.0.1:9"), None),
        Arc::new(Endless {
            root: root.to_owned(),
            noticed: Mutex::new(notices),
            cancelled: Mutex::new(cancelled),
            tells,
        }),
    );
    assert!(matches!(
        session.dispatch(&open(&song.to_string_lossy())),
        DispatchResult::Accepted { .. }
    ));
    engine.publish(
        |obs| {
            obs.playback.time_pos = Some(123.5);
            obs.playback.duration = Some(1800.0);
            obs.audio_metadata = Some(okp_mpv::AudioMetadata {
                title: Some("Song".to_owned()),
                artist: None,
                album: None,
            });
        },
        vec![MpvEvent::FileLoaded {
            video_dimensions: None,
        }],
    );
    assert!(wait_for(|| {
        lock(&session.shared.state).karaoke.view().state == KaraokeState::Idle
    }));
    (session, (noticed, says))
}

fn start_karaoke(session: &Session) {
    session.dispatch(&Command::Karaoke {
        action: KaraokeAction::Start {},
    });
    assert!(wait_for(|| {
        let mut state = lock(&session.shared.state);
        state.karaoke.poll();
        state.karaoke.view().state == KaraokeState::Uploading
    }));
}

#[test]
fn a_quit_waits_until_the_service_knows_and_saves_before_that() {
    let root = tempfile::tempdir().unwrap();
    let (session, (noticed, says)) = playing(root.path(), Duration::from_millis(100));
    start_karaoke(&session);

    drop(session);
    let ended = Instant::now();

    let said = says.try_recv();
    let waited = ended.saturating_duration_since(noticed.recv_timeout(WAIT_LIMIT).unwrap());
    // On a busy host the job itself can take longer than a quit waits.
    assert!(
        said.is_ok() || waited > KARAOKE_SHUTDOWN_GRACE / 2,
        "the quit did not wait for it"
    );
    let saved = said.unwrap_or_else(|_| says.recv_timeout(WAIT_LIMIT).unwrap());
    assert!(saved.contains("123.5"), "not saved by then: {saved}");
}

#[test]
fn a_service_that_does_not_answer_holds_a_quit_no_longer_than_its_limit() {
    let root = tempfile::tempdir().unwrap();
    let (session, (noticed, says)) = playing(root.path(), WAIT_LIMIT);
    start_karaoke(&session);

    drop(session);
    let ended = Instant::now();

    // Timed from the cancel, which comes once everything is saved, so no disk sync is in it.
    let waited = ended - noticed.recv_timeout(WAIT_LIMIT).unwrap();
    assert!(waited < Duration::from_secs(10), "{waited:?}");
    assert!(says.try_recv().is_err(), "the quit waited for the service");
}

#[test]
fn a_quit_without_a_job_has_nobody_to_wait_for() {
    let root = tempfile::tempdir().unwrap();
    let (session, _says) = playing(root.path(), Duration::ZERO);
    let mut state = lock(&session.shared.state);
    assert!(state.quit(&*session.shared.engine).is_none());
}

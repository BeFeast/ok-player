//! The karaoke badge of history rows: whether a ready karaoke result is cached for the
//! local file as it is now.
//!
//! The badge is derived from the karaoke cache, never stored in the history file. A query
//! must not touch the disk for it (shells query history on their UI thread), so it answers
//! from what the disk last said and only asks it about the rows again, each volume on a thread
//! of its own.
//! When a check changes an answer (a job finished, the file changed, the cache was cleared)
//! the session reports `history_changed`, and the shell's next query shows it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use okp_core::karaoke::KaraokeCache;

use super::disk::{DiskQuestions, News};
use super::wire::{HistoryEntry, HistoryQueryResult};
use crate::protocol::SourceKind;

/// The badge answers and what keeps them current.
pub(crate) struct KaraokeBadges {
    worker: Option<Worker>,
}

struct Worker {
    known: Mutex<HashMap<String, bool>>,
    questions: DiskQuestions<PathBuf, bool>,
    news: News,
}

impl KaraokeBadges {
    /// `cache_dir` is the session cache root (the karaoke cache lives under it); without one
    /// no row ever shows the badge. `waker` is called when there are answers.
    pub(crate) fn new(cache_dir: Option<PathBuf>, waker: Arc<dyn Fn() + Send + Sync>) -> Self {
        let questions = cache_dir.map(|cache_dir| {
            let cache = KaraokeCache::new(&cache_dir);
            DiskQuestions::new(move |media: &PathBuf| cache.has(media))
        });
        Self::asking(questions, waker)
    }

    fn asking(
        questions: Option<DiskQuestions<PathBuf, bool>>,
        waker: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let worker = questions.map(|questions| {
            questions.set_waker(waker);
            Worker {
                known: Mutex::default(),
                questions,
                news: News::default(),
            }
        });
        Self { worker }
    }

    /// Set the badge of every local, available row from the last answers, and have each of
    /// those rows checked again in the background.
    pub(crate) fn annotate(&self, result: &mut HistoryQueryResult) {
        let Some(worker) = &self.worker else {
            return;
        };
        let entries: Vec<&mut HistoryEntry> = match result {
            HistoryQueryResult::WelcomeShelf { entries, .. } => entries.iter_mut().collect(),
            HistoryQueryResult::Page { sections, .. } => sections
                .iter_mut()
                .flat_map(|section| section.entries.iter_mut())
                .collect(),
            HistoryQueryResult::Privacy { .. }
            | HistoryQueryResult::Missing { .. }
            | HistoryQueryResult::LibraryMarks { .. } => return,
        };
        let known = worker.take_answers();
        let mut check = Vec::with_capacity(entries.len());
        for entry in entries {
            if entry.source.kind != SourceKind::Local || entry.available == Some(false) {
                continue;
            }
            let path = &entry.source.location;
            if known.get(path) == Some(&true) {
                entry.karaoke = Some(true);
            }
            check.push((path.clone(), Some(path.into()), path.into()));
        }
        drop(known);
        worker.questions.ask(check);
    }

    /// True once after background checks changed answers, and not again right away.
    pub(crate) fn take_changed(&self, now: Instant) -> bool {
        self.worker.as_ref().is_some_and(|worker| {
            drop(worker.take_answers());
            worker.news.take(now)
        })
    }

    /// When [`Self::take_changed`] is worth asking again.
    pub(crate) fn next_report(&self) -> Option<Instant> {
        self.worker.as_ref()?.news.due()
    }
}

impl Worker {
    /// What is known, with what the disk has said since.
    fn take_answers(&self) -> std::sync::MutexGuard<'_, HashMap<String, bool>> {
        let mut known = lock(&self.known);
        for (path, ready) in self.questions.take() {
            if known.insert(path, ready).unwrap_or(false) != ready {
                self.news.add();
            }
        }
        known
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, SystemTime};

    use okp_core::karaoke::cache_key;

    use super::*;
    use crate::protocol::MediaSource;

    fn entry(location: &str, kind: SourceKind) -> HistoryEntry {
        HistoryEntry {
            source: MediaSource {
                kind,
                location: location.to_owned(),
                path_bytes: None,
            },
            title: "Song".to_owned(),
            location: String::new(),
            position: 0.0,
            duration: 0.0,
            progress: 0.0,
            state: super::super::wire::HistoryState::Finished,
            state_label: String::new(),
            when_label: String::new(),
            updated_at_unix: 0,
            resume_from: None,
            available: None,
            offline: None,
            karaoke: None,
            category: None,
            preview_from: None,
            group: None,
            hidden_from_continue: None,
            recent: None,
            remote_id: None,
            series_id: None,
            next_episode: None,
            device: None,
        }
    }

    fn shelf(entries: Vec<HistoryEntry>) -> HistoryQueryResult {
        HistoryQueryResult::WelcomeShelf {
            private_session: false,
            entries,
        }
    }

    fn badges(result: &HistoryQueryResult) -> Vec<Option<bool>> {
        match result {
            HistoryQueryResult::WelcomeShelf { entries, .. } => {
                entries.iter().map(|entry| entry.karaoke).collect()
            }
            _ => Vec::new(),
        }
    }

    fn cache_result(cache: &KaraokeCache, media: &Path) {
        let key = cache_key(media).unwrap();
        let staging = cache.stage(&key).unwrap();
        fs::write(
            staging.join(okp_core::karaoke::INSTRUMENTAL_ARTIFACT),
            b"stem",
        )
        .unwrap();
        cache.commit(&key, &staging, Some(1)).unwrap();
    }

    /// Query until the badges settle on `expected` (the first answer comes from the thread).
    fn settle(
        badges_index: &KaraokeBadges,
        make: impl Fn() -> HistoryQueryResult,
        expected: &[Option<bool>],
    ) {
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        loop {
            let mut result = make();
            badges_index.annotate(&mut result);
            if badges(&result) == expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "badges stayed {:?}",
                badges(&result)
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn badge_follows_the_cache_and_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("song.mp3");
        fs::write(&media, b"audio").unwrap();
        let other = dir.path().join("other.mp3");
        fs::write(&other, b"other").unwrap();
        let cache_root = dir.path().join("cache");
        let cache = KaraokeCache::new(&cache_root);
        let woken = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&woken);
        let index = KaraokeBadges::new(
            Some(cache_root),
            Arc::new(move || flag.store(true, Ordering::Release)),
        );
        let media_path = media.to_string_lossy().into_owned();
        let other_path = other.to_string_lossy().into_owned();
        let rows = || {
            let mut missing = entry(&media_path, SourceKind::Local);
            missing.available = Some(false);
            shelf(vec![
                entry(&media_path, SourceKind::Local),
                entry(&other_path, SourceKind::Local),
                entry(&media_path, SourceKind::Url),
                missing,
            ])
        };

        let now = Instant::now();
        let later = now + Duration::from_secs(3600);
        settle(&index, rows, &[None, None, None, None]);
        assert!(!index.take_changed(now), "an absent result is no change");

        cache_result(&cache, &media);
        settle(&index, rows, &[Some(true), None, None, None]);
        assert!(woken.load(Ordering::Acquire));
        assert!(index.take_changed(now));
        assert!(!index.take_changed(later));

        // The same path with another modification time is another file: no badge.
        let file = fs::File::options().write(true).open(&media).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(60))
            .unwrap();
        drop(file);
        settle(&index, rows, &[None, None, None, None]);
        assert!(index.take_changed(later));
    }

    /// The drive of one song does not answer. The others have their badges all the same.
    #[test]
    fn a_silent_drive_keeps_no_badge_of_the_others_back() {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Mutex::new(held);
        let silent = "/okp-silent/song.mp3";
        let questions = DiskQuestions::with_places(
            move |media: &PathBuf| {
                if media == Path::new(silent) {
                    let _ = lock(&held).recv_timeout(crate::WAIT_LIMIT);
                }
                true
            },
            &["/", "/okp-silent"],
        );
        let index = KaraokeBadges::asking(Some(questions), Arc::new(|| {}));
        let rows = || {
            shelf(vec![
                entry(silent, SourceKind::Local),
                entry("/music/song.mp3", SourceKind::Local),
            ])
        };
        settle(&index, rows, &[None, Some(true)]);
        drop(release);
        settle(&index, rows, &[Some(true), Some(true)]);
    }

    #[test]
    fn without_a_cache_dir_no_row_has_the_badge() {
        let index = KaraokeBadges::new(None, Arc::new(|| {}));
        let mut result = shelf(vec![entry("/music/song.mp3", SourceKind::Local)]);
        index.annotate(&mut result);
        assert_eq!(badges(&result), vec![None]);
        assert!(!index.take_changed(Instant::now()));
    }
}

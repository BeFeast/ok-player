//! The karaoke badge of history rows: whether a ready karaoke result is cached for the
//! local file as it is now.
//!
//! The badge is derived from the karaoke cache, never stored in the history file. A query
//! must not touch the disk for it (shells query history on their UI thread), so it answers
//! from what a background thread last found and hands that thread the rows to check again.
//! When a check changes an answer (a job finished, the file changed, the cache was cleared)
//! the session reports `history_changed`, and the shell's next query shows it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use okp_core::karaoke::{KaraokeCache, cache_key};

use super::wire::{HistoryEntry, HistoryQueryResult};
use crate::protocol::SourceKind;

type Known = Arc<Mutex<HashMap<String, bool>>>;

/// The badge answers and the thread that keeps them current.
pub(crate) struct KaraokeBadges {
    worker: Option<Worker>,
}

struct Worker {
    known: Known,
    requests: Sender<Vec<String>>,
    changed: Arc<AtomicBool>,
}

impl KaraokeBadges {
    /// `cache_dir` is the session cache root (the karaoke cache lives under it); without one
    /// no row ever shows the badge. `waker` is called when an answer changes.
    pub(crate) fn new(cache_dir: Option<PathBuf>, waker: Arc<dyn Fn() + Send + Sync>) -> Self {
        let worker = cache_dir.and_then(|cache_dir| {
            let known = Known::default();
            let changed = Arc::new(AtomicBool::new(false));
            let (requests, inbox) = mpsc::channel();
            let thread_known = Arc::clone(&known);
            let thread_changed = Arc::clone(&changed);
            thread::Builder::new()
                .name("okp-session-karaoke-badges".to_owned())
                .spawn(move || {
                    run(
                        &KaraokeCache::new(&cache_dir),
                        &inbox,
                        &thread_known,
                        &thread_changed,
                        &*waker,
                    );
                })
                .ok()
                .map(|_| Worker {
                    known,
                    requests,
                    changed,
                })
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
        let known = lock(&worker.known);
        let mut check = Vec::with_capacity(entries.len());
        for entry in entries {
            if entry.source.kind != SourceKind::Local || entry.available == Some(false) {
                continue;
            }
            if known.get(&entry.source.location) == Some(&true) {
                entry.karaoke = Some(true);
            }
            check.push(entry.source.location.clone());
        }
        drop(known);
        if !check.is_empty() {
            let _ = worker.requests.send(check);
        }
    }

    /// True once after a background check changed an answer.
    pub(crate) fn take_changed(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| worker.changed.swap(false, Ordering::AcqRel))
    }
}

/// Whether a ready karaoke result is cached for `path` as the file is now.
pub(crate) fn has_cached_karaoke(cache: &KaraokeCache, path: &Path) -> bool {
    cache_key(path).is_ok_and(|key| cache.read(&key).is_some())
}

fn run(
    cache: &KaraokeCache,
    inbox: &Receiver<Vec<String>>,
    known: &Known,
    changed: &AtomicBool,
    waker: &(dyn Fn() + Send + Sync),
) {
    while let Ok(first) = inbox.recv() {
        // Queries that arrived meanwhile ask for the same rows; check each path once.
        let mut paths = first;
        while let Ok(more) = inbox.try_recv() {
            paths.extend(more);
        }
        paths.sort();
        paths.dedup();
        let mut any = false;
        for path in paths {
            let ready = has_cached_karaoke(cache, Path::new(&path));
            let previous = lock(known).insert(path, ready);
            any |= previous.unwrap_or(false) != ready;
        }
        if any {
            changed.store(true, Ordering::Release);
            waker();
        }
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
    use std::time::{Duration, Instant, SystemTime};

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

        settle(&index, rows, &[None, None, None, None]);
        assert!(!index.take_changed(), "an absent result is no change");

        cache_result(&cache, &media);
        settle(&index, rows, &[Some(true), None, None, None]);
        assert!(woken.load(Ordering::Acquire));
        assert!(index.take_changed());
        assert!(!index.take_changed());

        // The same path with another modification time is another file: no badge.
        let file = fs::File::options().write(true).open(&media).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(60))
            .unwrap();
        drop(file);
        settle(&index, rows, &[None, None, None, None]);
        assert!(index.take_changed());
    }

    #[test]
    fn without_a_cache_dir_no_row_has_the_badge() {
        let index = KaraokeBadges::new(None, Arc::new(|| {}));
        let mut result = shelf(vec![entry("/music/song.mp3", SourceKind::Local)]);
        index.annotate(&mut result);
        assert_eq!(badges(&result), vec![None]);
        assert!(!index.take_changed());
    }
}

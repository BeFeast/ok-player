use super::*;
use std::sync::Arc;

type Work = Box<dyn FnOnce(&mut SubtitleChoices, &mut Index) + Send>;

#[derive(Debug)]
pub(super) struct Background {
    work: mpsc::Sender<Work>,
    thread: std::thread::JoinHandle<()>,
    film: String,
    snapshot: Option<Snapshot>,
    reply: Option<PendingRead>,
    refresh_after: Instant,
    waiting_since: Instant,
    saved_assets: Vec<String>,
}

#[derive(Debug)]
struct PendingRead {
    _live: Arc<()>,
    result: mpsc::Receiver<Snapshot>,
}

#[derive(Debug)]
struct Snapshot {
    entry: Option<Value>,
    kept: Vec<String>,
}

#[derive(Default)]
struct Index {
    stamp: Option<Vec<FileStamp>>,
    films: Map<String, Value>,
    cleared: Option<f64>,
    removals_pending: bool,
}

type FileStamp = Option<(SystemTime, u64)>;

impl Index {
    fn snapshot(&mut self, choices: &SubtitleChoices, film: &str) -> Snapshot {
        let file = choices
            .file
            .as_deref()
            .expect("background store has a path");
        let lock = lock_file(file);
        let removals = super::super::stored_subtitles::removals(file);
        let clears = history_clears(file);
        let stamp: Vec<_> = [file, &lock, &removals, &clears]
            .into_iter()
            .chain(choices.legacy.as_deref())
            .map(|path| {
                let metadata = path.metadata().ok()?;
                Some((metadata.modified().ok()?, metadata.len()))
            })
            .collect();
        if self.stamp.as_ref() != Some(&stamp) {
            let legacy = choices.legacy.as_deref();
            self.cleared = cleared(file);
            self.removals_pending = super::super::stored_subtitles::has_removals(file);
            let pending = history_clear_markers(file).is_ok_and(|markers| !markers.is_empty());
            let read = if pending {
                // Retry on the next poll while another player owns the lock.
                apply_history_clears(file, legacy).and_then(|()| read_store(file, legacy))
            } else {
                read_store(file, legacy)
            };
            match read {
                Ok(films) => {
                    self.films = films;
                    self.stamp = Some(stamp);
                    if pending {
                        self.cleared = cleared(file);
                    }
                }
                Err(_) => {
                    self.films.clear();
                    self.stamp = None;
                    if pending {
                        return Snapshot {
                            entry: None,
                            kept: Vec::new(),
                        };
                    }
                }
            }
        }
        let entry = self.films.get(film);
        let kept = if self.removals_pending {
            Vec::new()
        } else {
            SubtitleChoices::kept_ids(file, film, entry).collect()
        };
        let mut entry = entry.cloned();
        if let Some(change) = choices.unsaved.get(film) {
            let change = change.holding(entry.as_ref(), choices.written.get(film), self.cleared);
            if change.latest().is_some() {
                change.apply(entry.get_or_insert_with(|| json!({"delay": 0.0})));
            }
        }
        Snapshot { entry, kept }
    }
}

impl Background {
    pub(super) fn start(mut choices: SubtitleChoices) -> Self {
        let (work, queue) = mpsc::channel::<Work>();
        let thread = std::thread::spawn(move || {
            choices.retry_history_clear();
            let mut index = Index::default();
            for run in queue {
                run(&mut choices, &mut index);
            }
            choices.save();
        });
        Self {
            work,
            thread,
            film: String::new(),
            snapshot: None,
            reply: None,
            refresh_after: Instant::now(),
            waiting_since: Instant::now(),
            saved_assets: Vec::new(),
        }
    }

    pub(super) fn finish(self) -> std::thread::JoinHandle<()> {
        drop(self.reply);
        drop(self.work);
        self.thread
    }

    pub(super) fn send(&self, work: impl FnOnce(&mut SubtitleChoices) + Send + 'static) {
        let _ = self.work.send(Box::new(move |choices, _| work(choices)));
    }

    pub(super) fn invalidate(&mut self) {
        self.saved_assets.clear();
        self.snapshot = None;
        self.reply = None;
        self.refresh_after = Instant::now();
        self.waiting_since = self.refresh_after;
    }

    pub(super) fn refresh(&mut self, film: &str) -> bool {
        if self.film != film {
            self.invalidate();
            self.film = film.to_owned();
        }
        if let Some(reply) = &self.reply {
            match reply.result.try_recv() {
                Ok(snapshot) => {
                    self.saved_assets.clear();
                    self.snapshot = Some(snapshot);
                    self.reply = None;
                    self.refresh_after = Instant::now() + Duration::from_millis(250);
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.snapshot = Some(Snapshot {
                        entry: None,
                        kept: Vec::new(),
                    });
                    self.reply = None;
                    return true;
                }
            }
        }
        if self.reply.is_none() && Instant::now() >= self.refresh_after {
            self.request_snapshot();
        }
        self.snapshot.is_some() || self.wait_expired(film)
    }

    pub(super) fn wait_expired(&self, film: &str) -> bool {
        self.film == film && self.waiting_since.elapsed() >= Duration::from_secs(2)
    }

    fn request_snapshot(&mut self) {
        let (answer, result) = mpsc::channel();
        let live = Arc::new(());
        let current = Arc::downgrade(&live);
        let film = self.film.clone();
        let _ = self.work.send(Box::new(move |choices, index| {
            if current.strong_count() != 0 {
                let _ = answer.send(index.snapshot(choices, &film));
            }
        }));
        self.reply = Some(PendingRead {
            _live: live,
            result,
        });
    }

    pub(super) fn has_snapshot(&self, film: &str) -> bool {
        self.snapshot(film).is_some()
    }

    pub(super) fn choice(&self, film: &str) -> Option<Choice> {
        self.snapshot(film)?.entry.as_ref().map(Choice::of_entry)
    }

    pub(super) fn saved_asset(&mut self, film: &str, id: String) {
        if self.film != film {
            self.invalidate();
            self.film = film.to_owned();
        }
        self.saved_assets.push(id);
        self.request_snapshot();
    }

    pub(super) fn has_kept(&self, film: &str, id: &str) -> bool {
        self.film == film
            && (self.saved_assets.iter().any(|it| it == id)
                || self
                    .snapshot(film)
                    .is_some_and(|snapshot| snapshot.kept.iter().any(|it| it == id)))
    }

    fn snapshot(&self, film: &str) -> Option<&Snapshot> {
        (self.film == film)
            .then_some(self.snapshot.as_ref())
            .flatten()
    }

    pub(super) fn save(&mut self, changes: BTreeMap<String, Change>) {
        if changes.is_empty() {
            return;
        }
        if let Some(change) = changes.get(&self.film)
            && let Some(snapshot) = &mut self.snapshot
        {
            change.apply(snapshot.entry.get_or_insert_with(|| json!({"delay": 0.0})));
        }
        let _ = self.work.send(Box::new(move |choices, index| {
            for (film, change) in changes {
                let pending = choices.unsaved.entry(film).or_default();
                pending.pick = change.pick.or(pending.pick.take());
                pending.second = change.second.or(pending.second.take());
                pending.on = change.on.or(pending.on.take());
                for (name, (mut moved, at)) in change.delays {
                    if let Some((waiting, _)) = pending.delays.get(&name) {
                        moved.before = waiting.before;
                        moved.is_own |= waiting.is_own;
                    }
                    pending.delays.insert(name, (moved, at));
                }
            }
            choices.save();
            index.stamp = None;
        }));
        // A queued read may describe the store before this write.
        self.request_snapshot();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r2_writing_a_secondary_choice_does_not_publish_a_partial_snapshot() {
        let folder = tempfile::tempdir().unwrap();
        let index = folder.path().join("subtitles.json");
        std::fs::write(
            &index,
            json!({"film": {"used": now(), "delay": 0, "pick": {"off": {}}}}).to_string(),
        )
        .unwrap();
        let mut choices = SubtitleChoices::at(index);
        choices.use_background_storage();
        let (release, blocked) = mpsc::channel();
        choices.on_storage_worker(move |_| {
            let _ = blocked.recv_timeout(Duration::from_secs(5));
        });
        assert!(!choices.choice_ready("film"));
        choices.keep_pick(Place::Second, "film", Pick::Off, 0);
        let ready_before_disk = choices.choice_ready("film");
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            choices.choice_ready("film");
            if choices
                .choice("film")
                .is_some_and(|choice| choice.pick == Some(Pick::Off))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let choice = choices.choice("film").unwrap();
        assert_eq!(
            (choice.pick, choice.second),
            (Some(Pick::Off), Some(Pick::Off))
        );
        assert!(
            !ready_before_disk,
            "partial choice was mistaken for disk data"
        );
    }
}

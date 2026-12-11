use super::*;

use std::fs::File;
use std::io::{BufWriter, Write};
use std::sync::Condvar;
use std::sync::atomic::{AtomicU64, Ordering};

use okp_core::presentation_evidence::{
    PRESENTATION_EVIDENCE_SCHEMA_VERSION, PresentationAction, PresentationBackend,
    PresentationRecord,
};

pub(crate) struct PresentationRecorder {
    queue: Arc<PresentationQueue>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    sequence: AtomicU64,
    backend: Mutex<PresentationBackend>,
}

struct PresentationQueue {
    state: Mutex<PresentationQueueState>,
    wake: Condvar,
}

struct PresentationQueueState {
    pending: Vec<QueuedPresentationRecord>,
    shutdown: bool,
}

enum QueuedPresentationRecord {
    Present {
        monotonic_ns: u64,
        sequence: u64,
        width: i32,
        height: i32,
        boundary: &'static str,
    },
    Evidence {
        record: PresentationRecord,
        flush: bool,
    },
}

impl QueuedPresentationRecord {
    fn into_record(self) -> (PresentationRecord, bool) {
        match self {
            Self::Present {
                monotonic_ns,
                sequence,
                width,
                height,
                boundary,
            } => (
                PresentationRecord::Present {
                    monotonic_ns,
                    sequence,
                    width,
                    height,
                    boundary: boundary.to_owned(),
                },
                false,
            ),
            Self::Evidence { record, flush } => (record, flush),
        }
    }
}

impl PresentationRecorder {
    pub(crate) fn from_env(backend: PresentationBackend) -> Option<Arc<Self>> {
        let path = env::var_os("OKP_PRESENT_LOG")?;
        Self::create(std::path::Path::new(&path), backend)
    }

    fn create(path: &std::path::Path, backend: PresentationBackend) -> Option<Arc<Self>> {
        let file = match File::create(path) {
            Ok(file) => file,
            Err(error) => {
                eprintln!("Failed to create presentation evidence log: {error}");
                return None;
            }
        };
        let queue = Arc::new(PresentationQueue {
            state: Mutex::new(PresentationQueueState {
                pending: Vec::with_capacity(256),
                shutdown: false,
            }),
            wake: Condvar::new(),
        });
        let worker_queue = Arc::clone(&queue);
        let worker = match std::thread::Builder::new()
            .name("okp-presentation-evidence".to_owned())
            .spawn(move || write_presentation_records(BufWriter::new(file), worker_queue))
        {
            Ok(worker) => worker,
            Err(error) => {
                eprintln!("Failed to start presentation evidence writer: {error}");
                return None;
            }
        };
        let recorder = Arc::new(Self {
            queue,
            worker: Mutex::new(Some(worker)),
            sequence: AtomicU64::new(0),
            backend: Mutex::new(backend),
        });
        recorder.write(QueuedPresentationRecord::Evidence {
            record: PresentationRecord::Session {
                schema_version: PRESENTATION_EVIDENCE_SCHEMA_VERSION,
                backend,
            },
            flush: true,
        });
        Some(recorder)
    }

    pub(crate) fn record_present(&self, size: okp_mpv::RenderTargetSize, boundary: &'static str) {
        self.write(QueuedPresentationRecord::Present {
            monotonic_ns: monotonic_ns(),
            sequence: self.sequence.fetch_add(1, Ordering::Relaxed),
            width: size.width,
            height: size.height,
            boundary,
        });
    }

    fn record_backend(&self, monotonic_ns: u64, backend: PresentationBackend) {
        let mut current = self
            .backend
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *current == backend {
            return;
        }
        *current = backend;
        drop(current);
        self.write(QueuedPresentationRecord::Evidence {
            record: PresentationRecord::BackendSelected {
                monotonic_ns,
                backend,
            },
            flush: true,
        });
    }

    pub(crate) fn record_wayland_feedback(
        &self,
        backend: PresentationBackend,
        feedback: okp_mpv::WaylandPresentationFeedback,
    ) {
        let observed_monotonic_ns = match feedback {
            okp_mpv::WaylandPresentationFeedback::Presented {
                observed_monotonic_ns,
                ..
            }
            | okp_mpv::WaylandPresentationFeedback::Discarded {
                observed_monotonic_ns,
            } => observed_monotonic_ns,
        };
        self.record_backend(observed_monotonic_ns, backend);
        let record = match feedback {
            okp_mpv::WaylandPresentationFeedback::Presented {
                observed_monotonic_ns,
                presented_ns,
                refresh_ns,
                sequence,
                flags,
                width,
                height,
            } => PresentationRecord::CompositorPresented {
                monotonic_ns: observed_monotonic_ns,
                backend,
                presented_ns,
                sequence,
                refresh_ns,
                flags,
                width,
                height,
            },
            okp_mpv::WaylandPresentationFeedback::Discarded {
                observed_monotonic_ns,
            } => PresentationRecord::CompositorDiscarded {
                monotonic_ns: observed_monotonic_ns,
                backend,
            },
        };
        self.write(QueuedPresentationRecord::Evidence {
            record,
            flush: false,
        });
    }

    pub(crate) fn record_playback(
        &self,
        playback: PlaybackState,
        diagnostics: okp_mpv::PlaybackDiagnostics,
    ) {
        self.write(QueuedPresentationRecord::Evidence {
            record: PresentationRecord::Playback {
                monotonic_ns: monotonic_ns(),
                time_pos: playback.time_pos,
                speed: playback.speed.unwrap_or(1.0),
                hwdec_current: diagnostics.hwdec_current,
                decoder_drops: diagnostics.decoder_drops,
                vo_drops: diagnostics.vo_drops,
            },
            flush: false,
        });
    }

    pub(crate) fn record_gtk_timing(
        &self,
        sequence: u64,
        counter: i64,
        phase: &str,
        details: serde_json::Value,
    ) {
        // This opt-in high-frequency path is bounded independently of ordinary
        // session/action evidence. Lost diagnostics never delay playback.
        let mut state = self.queue.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.pending.len() >= 4096 {
            return;
        }
        state.pending.push(QueuedPresentationRecord::Evidence {
            record: PresentationRecord::GtkRenderTiming {
                monotonic_ns: monotonic_ns(),
                render_sequence: sequence,
                frame_counter: counter,
                phase: phase.to_owned(),
                details,
            },
            flush: false,
        });
    }

    pub(crate) fn record_slow_gtk_section(&self, phase: &str, started_ns: u64) {
        let elapsed_ns = monotonic_ns().saturating_sub(started_ns);
        if elapsed_ns >= 250_000_000 {
            self.record_gtk_timing(
                0,
                -1,
                phase,
                serde_json::json!({"started_ns": started_ns, "elapsed_ns": elapsed_ns}),
            );
        }
    }

    pub(crate) fn record_action(&self, action: PresentationAction) {
        self.write(QueuedPresentationRecord::Evidence {
            record: PresentationRecord::Action {
                monotonic_ns: monotonic_ns(),
                action,
            },
            flush: true,
        });
    }

    fn write(&self, record: QueuedPresentationRecord) {
        let flush = matches!(
            record,
            QueuedPresentationRecord::Evidence { flush: true, .. }
        );
        self.queue
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pending
            .push(record);
        if flush {
            self.queue.wake.notify_one();
        }
    }
}

impl Drop for PresentationRecorder {
    fn drop(&mut self) {
        self.queue
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .shutdown = true;
        self.queue.wake.notify_one();
        if let Some(worker) = self
            .worker
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            && worker.join().is_err()
        {
            eprintln!("Presentation evidence writer panicked");
        }
    }
}

fn write_presentation_records(mut writer: BufWriter<File>, queue: Arc<PresentationQueue>) {
    loop {
        let (records, shutdown) = {
            let state = queue
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let (mut state, _) = queue
                .wake
                .wait_timeout(state, Duration::from_secs(1))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let records = std::mem::replace(&mut state.pending, Vec::with_capacity(256));
            (records, state.shutdown)
        };
        // Every batch reaches the file. A record's `flush` only decides whether it wakes the
        // writer at once; the rest are written on the next wake, at most a second later. Readers
        // follow the log while the app runs (the AppImage launch smoke counts frames in it), so
        // records left in the 8 KiB buffer until it filled made a live surface look stalled
        // (#1083).
        let flush = shutdown || !records.is_empty();
        for queued in records {
            let (record, _wakes_writer) = queued.into_record();
            let json = match serde_json::to_string(&record) {
                Ok(json) => json,
                Err(error) => {
                    eprintln!("Failed to serialize presentation evidence: {error}");
                    continue;
                }
            };
            if writeln!(writer, "{json}").is_err() {
                eprintln!("Failed to write presentation evidence");
                return;
            }
        }
        if flush && writer.flush().is_err() {
            eprintln!("Failed to flush presentation evidence");
            return;
        }
        if shutdown {
            return;
        }
    }
}

pub(crate) fn monotonic_ns() -> u64 {
    let mut timestamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut timestamp) } != 0 {
        return 0;
    }
    u64::try_from(timestamp.tv_sec)
        .unwrap_or_default()
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::try_from(timestamp.tv_nsec).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records that do not wake the writer (presents, GTK render timing) still reach the file
    /// while the app runs, not only when 8 KiB have piled up or the recorder is dropped (#1083).
    #[test]
    fn unwoken_records_reach_the_file_while_the_recorder_is_alive() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("presentation.jsonl");
        let recorder =
            PresentationRecorder::create(&path, PresentationBackend::GtkGlArea).expect("recorder");
        recorder.record_gtk_timing(1, 0, "render-entry", serde_json::json!({"time_pos": 1.0}));
        recorder.record_present(
            okp_mpv::RenderTargetSize {
                width: 640,
                height: 360,
            },
            "gtk-glarea-render",
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut text = String::new();
        while std::time::Instant::now() < deadline {
            text = std::fs::read_to_string(&path).unwrap_or_default();
            if text.contains("gtk-glarea-render") && text.contains("render-entry") {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            text.contains("\"render-entry\"") && text.contains("\"gtk-glarea-render\""),
            "live log holds only: {text}"
        );
        drop(recorder);
    }

    #[test]
    fn monotonic_evidence_clock_does_not_move_backwards() {
        let first = monotonic_ns();
        let second = monotonic_ns();
        assert!(second >= first);
    }
}

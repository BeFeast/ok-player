//! A separate, audio-only playlist keeps the user's regular session and its
//! queue paused at their original position. mpv owns transitions between songs.
use super::{EndFileReason, Mpv, MpvError, MpvEvent};
use okp_core::album_queue::{AlbumEdit, AlbumQueue};

pub struct AlbumPlayer {
    mpv: Mpv,
    queue: AlbumQueue,
    grants: [String; 2],
    eof: bool,
    failed: bool,
}

pub struct AlbumState {
    pub index: usize,
    pub next: Option<usize>,
    pub position: Option<f64>,
    pub paused: bool,
    pub codec: Option<String>,
    pub finished: bool,
    pub failed: bool,
}

impl AlbumPlayer {
    /// Only opaque, already-authorized Jellyfin music grants are playable here.
    fn valid(stream: &str) -> bool {
        stream
            .strip_prefix("okpjellyfin://")
            .and_then(|s| s.split_once("/Music."))
            .is_some_and(|(key, ext)| {
                key.len() == 32
                    && key.bytes().all(|c| c.is_ascii_hexdigit())
                    && !ext.is_empty()
                    && ext.bytes().all(|c| c.is_ascii_alphanumeric())
            })
    }

    pub fn open(
        stream: &str,
        start: usize,
        count: usize,
        silent: bool,
        volume: f64,
    ) -> Option<Self> {
        if !Self::valid(stream) {
            return None;
        }
        let queue = AlbumQueue::new(start, count)?;
        // Builds without scripting omit ytdl entirely. A missing hook is already disabled.
        let mpv = Mpv::create_uninitialized_handle().ok()?;
        mpv.set_option_if_supported("ytdl", "no").ok()?;
        for (name, value) in [
            ("config", "no"),
            ("terminal", "no"),
            ("idle", "yes"),
            ("vid", "no"),
            ("sub-auto", "no"),
            ("audio-file-auto", "no"),
            ("gapless-audio", "yes"),
            ("prefetch-playlist", "yes"),
        ] {
            mpv.set_option(name, value).ok()?;
        }
        if silent {
            mpv.set_option("ao", "null").ok()?;
        }
        mpv.set_option("volume", &volume.clamp(0.0, 150.0).to_string())
            .ok()?;
        let mut mpv = mpv.initialize().ok()?;
        mpv.discover_audio = false;
        mpv.discover_subtitles = false;
        mpv.start_event_pump_without_audio_devices();
        mpv.command(&["loadfile", stream, "replace"]).ok()?;
        Some(Self {
            mpv,
            queue,
            grants: [stream.to_owned(), String::new()],
            eof: false,
            failed: false,
        })
    }

    pub fn append(&mut self, index: usize, stream: &str) -> bool {
        if !Self::valid(stream) || self.queue.next_request() != Some(index) {
            return false;
        }
        if self
            .mpv
            .command(&["loadfile", stream, "append-play"])
            .is_err()
        {
            return false;
        }
        self.grants.rotate_left(1);
        okp_core::jellyfin::discard_music_stream(&self.grants[1]);
        self.grants[1] = stream.to_owned();
        self.queue.submitted(index)
    }

    pub fn queue(&self) -> &AlbumQueue {
        &self.queue
    }

    pub fn edit(&mut self, current: usize, target: usize, edit: AlbumEdit) -> Result<(), MpvError> {
        self.state()?;
        let Some(updated) = self.queue.edited(current, target, edit) else {
            return Ok(());
        };
        if self.queue.prepared() != updated.prepared() {
            // Preserve the active recording, including its seek position.
            // A racing EOF may have already made the old successor current.
            self.mpv.command(&["playlist-clear"])?;
            if self
                .mpv
                .reader()
                .get_string("playlist/0/filename")?
                .as_ref()
                == Some(&self.grants[1])
            {
                self.queue.advanced_during_clear();
                return Ok(());
            }
            okp_core::jellyfin::discard_music_stream(&self.grants[1]);
            self.grants[1].clear();
        }
        self.queue = updated;
        Ok(())
    }

    /// A handoff waits for the worker to acknowledge pause before the
    /// other player is allowed to produce sound.
    pub fn set_paused(&self, paused: bool) -> Result<(), MpvError> {
        self.mpv
            .command(&["set", "pause", if paused { "yes" } else { "no" }])
    }

    pub fn toggle(&self) -> Result<(), MpvError> {
        self.mpv.cycle_pause()
    }
    pub fn set_volume(&self, volume: f64) -> Result<(), MpvError> {
        self.mpv.set_volume(volume)
    }
    pub fn seek(&self, seconds: f64) -> Result<(), MpvError> {
        self.mpv.seek_absolute(seconds)
    }

    /// Called only on a worker. Read the entry and time together and let the
    /// engine finish draining its audio device before signalling completion.
    pub fn state(&mut self) -> Result<AlbumState, MpvError> {
        for event in self.mpv.take_lifecycle_events() {
            match event {
                MpvEvent::EndFile {
                    reason: EndFileReason::Eof,
                    ..
                } => self.eof = true,
                MpvEvent::EndFile {
                    reason: EndFileReason::Error(_),
                    ..
                } => self.failed = true,
                MpvEvent::FileLoaded { .. } => self.eof = false,
                _ => {}
            }
        }
        let reader = self.mpv.reader();
        let pos = reader.get_i64("playlist-pos")?;
        let position = reader.get_double("time-pos")?;
        if let Some(i) = pos.and_then(|v| usize::try_from(v).ok()) {
            self.queue.observe(i);
        }
        let drained = self.eof && reader.get_flag("idle-active")? == Some(true);
        if drained {
            self.queue.drained();
        }
        Ok(AlbumState {
            index: self.queue.current(),
            next: self.queue.next_request(),
            position,
            paused: reader.get_flag("pause")?.unwrap_or(false),
            codec: reader.get_string("audio-codec-name")?,
            finished: drained && self.queue.finished(),
            failed: self.failed,
        })
    }
}

impl Drop for AlbumPlayer {
    fn drop(&mut self) {
        for grant in &self.grants {
            okp_core::jellyfin::discard_music_stream(grant);
        }
    }
}

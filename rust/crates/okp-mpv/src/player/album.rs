//! A separate, audio-only playlist keeps the user's regular session and its
//! queue paused at their original position. mpv owns transitions between songs.
use super::{EndFileReason, Mpv, MpvError, MpvEvent, load_command_args};
use okp_core::album_queue::{AlbumEdit, AlbumQueue};
use okp_core::jellyfin::{broke_off, discard_music_stream, hold_break};

pub struct AlbumPlayer {
    mpv: Mpv,
    queue: AlbumQueue,
    /// The streams of the current song and of the one that is prepared.
    grants: [String; 2],
    eof: bool,
    failed: bool,
    /// Where the current song was last sent to: a stream can break before the first note.
    start: f64,
    /// The connection was lost in the current song, and everything that had arrived was played. Where
    /// it stopped, or where the listener wants to go on.
    broken: Option<f64>,
}

pub struct AlbumState {
    pub index: usize,
    pub next: Option<usize>,
    pub position: Option<f64>,
    pub paused: bool,
    pub codec: Option<String>,
    pub finished: bool,
    pub failed: bool,
    /// The connection was lost before the end of the song. It waits at `position` for
    /// [`AlbumPlayer::retry`], and nothing follows it until then.
    pub broken: bool,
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
        Self::open_at(stream, start, count, silent, volume, None)
    }

    /// Apply pause before the decoder can output its first sample. The start
    /// option belongs only to this recording, never the prepared successor.
    pub fn open_at(
        stream: &str,
        start: usize,
        count: usize,
        silent: bool,
        volume: f64,
        paused_at: Option<f64>,
    ) -> Option<Self> {
        if !Self::valid(stream) || paused_at.is_some_and(|at| !at.is_finite() || at < 0.0) {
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
            ("title", "OK Player"),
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
        mpv.prepare_subtitle_layout = false;
        mpv.start_event_pump_without_audio_devices();
        if let Some(at) = paused_at {
            mpv.command(&["set", "pause", "yes"]).ok()?;
            let options = [("start", at.to_string())];
            let args = load_command_args(stream, &options, mpv.loadfile_has_index);
            mpv.command(&args.iter().map(String::as_str).collect::<Vec<_>>())
                .ok()?;
        } else {
            mpv.command(&["loadfile", stream, "replace"]).ok()?;
        }
        Some(Self {
            mpv,
            queue,
            grants: [stream.to_owned(), String::new()],
            eof: false,
            failed: false,
            start: paused_at.unwrap_or(0.0),
            broken: None,
        })
    }

    pub fn append(&mut self, index: usize, stream: &str) -> bool {
        if !Self::valid(stream) || self.next_request() != Some(index) {
            return false;
        }
        // Before the engine has it: the current song can break at any time.
        hold_break(&self.grants[0], true);
        if self
            .mpv
            .command(&["loadfile", stream, "append-play"])
            .is_err()
        {
            hold_break(&self.grants[0], false);
            return false;
        }
        self.grants[1] = stream.to_owned();
        self.queue.submitted(index)
    }

    /// The song to prepare now. None follows one whose connection was lost.
    pub fn next_request(&self) -> Option<usize> {
        if self.broken.is_some() || broke_off(&self.grants[0]) {
            return None;
        }
        self.queue.next_request()
    }

    /// Go on in the song that broke off, where it stopped. `stream` is a new grant for it.
    pub fn retry(&mut self, stream: &str) -> bool {
        let Some(place) = self.broken.filter(|_| Self::valid(stream)) else {
            return false;
        };
        let start = [("start", format!("{place:.3}"))];
        let load = load_command_args(stream, &start, self.mpv.loadfile_has_index);
        let load = load.iter().map(String::as_str).collect::<Vec<_>>();
        if self.set_paused(false).is_err() || self.mpv.command(&load).is_err() {
            return false;
        }
        discard_music_stream(&self.grants[0]);
        self.grants[0] = stream.to_owned();
        self.queue.reloaded();
        (self.eof, self.failed) = (false, false);
        self.start = place;
        self.broken = None;
        true
    }

    pub fn queue(&self) -> &AlbumQueue {
        &self.queue
    }

    pub fn edit(&mut self, current: usize, target: usize, edit: AlbumEdit) -> Result<(), MpvError> {
        self.state()?;
        let Some(updated) = self.queue.edited(current, target, edit) else {
            return Ok(());
        };
        if self.queue.prepared() != updated.prepared() && !self.take_back_next()? {
            return Ok(());
        }
        self.queue = updated;
        Ok(())
    }

    /// Preserve the active recording, including its seek position, and nothing after it. False when
    /// a racing EOF has already made the old successor current.
    fn take_back_next(&mut self) -> Result<bool, MpvError> {
        self.mpv.command(&["playlist-clear"])?;
        let first = self.mpv.reader().get_string("playlist/0/filename")?;
        if first.as_ref() == Some(&self.grants[1]) {
            self.queue.advanced_during_clear();
            self.advanced();
            return Ok(false);
        }
        hold_break(&self.grants[0], false);
        discard_music_stream(&self.grants[1]);
        self.grants[1].clear();
        Ok(true)
    }

    /// The prepared song is the current one now.
    fn advanced(&mut self) {
        hold_break(&self.grants[0], false);
        self.grants[0] = std::mem::take(&mut self.grants[1]);
        self.start = 0.0;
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
    pub fn seek(&mut self, seconds: f64) -> Result<(), MpvError> {
        // Nothing is open after a break, and the retry goes there.
        if let Some(place) = &mut self.broken {
            *place = seconds.max(0.0);
            return Ok(());
        }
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
        // A read that failed waits for this, and what was read before still plays.
        if self.queue.prepared().is_some() && broke_off(&self.grants[0]) && self.take_back_next()? {
            self.queue.reloaded();
        }
        let reader = self.mpv.reader();
        let pos = reader.get_i64("playlist-pos")?;
        let position = reader.get_double("time-pos")?;
        let before = self.queue.current();
        if let Some(i) = pos.and_then(|v| usize::try_from(v).ok()) {
            self.queue.observe(i);
        }
        let idle = reader.get_flag("idle-active")? == Some(true);
        let drained = self.eof && idle;
        if drained {
            self.queue.drained();
        }
        if self.queue.current() != before {
            self.advanced();
        }
        let paused = reader.get_flag("pause")?.unwrap_or(false);
        let codec = reader.get_string("audio-codec-name")?;
        // A song that breaks before the engine knows what it is ends as an error.
        if idle && (self.eof || self.failed) && self.broken.is_none() && broke_off(&self.grants[0])
        {
            self.broken = Some(self.mpv.last_place().unwrap_or(self.start));
            self.failed = false;
        }
        let broken = self.broken.is_some();
        Ok(AlbumState {
            index: self.queue.current(),
            next: self.next_request(),
            // A second switch can pause the restored song before its first time report.
            position: self
                .broken
                .or(position)
                .or_else(|| paused.then_some(self.start)),
            paused: paused || broken,
            codec,
            finished: drained && self.queue.finished() && !broken,
            // One that broke is about to stand still, and is no failure.
            failed: self.failed && !self.grants.iter().any(|it| broke_off(it)),
            broken,
        })
    }
}

impl Drop for AlbumPlayer {
    fn drop(&mut self) {
        // Nobody answers from here on.
        hold_break(&self.grants[0], false);
        for grant in &self.grants {
            discard_music_stream(grant);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AlbumPlayer;

    #[test]
    fn the_album_player_names_the_player_in_the_sound_stream() {
        if !super::super::tests::enter_real_mpv_case(
            "album-player-title",
            "player::album::tests::the_album_player_names_the_player_in_the_sound_stream",
        ) {
            return;
        }
        let player = AlbumPlayer::open(
            "okpjellyfin://00000000000000000000000000000001/Music.flac",
            0,
            1,
            true,
            50.0,
        )
        .expect("the album player initializes");
        player
            .mpv
            .command(&["set", "force-media-title", "Private Song"])
            .unwrap();
        assert_eq!(
            player.mpv.reader().get_string("title").unwrap().as_deref(),
            Some("OK Player")
        );
    }
}

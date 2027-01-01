//! Subtitles of a film for AVPlayer: WebVTT renditions of the loopback stream.
//!
//! The server gives every text track as SubRip, whatever the film holds. Here it becomes
//! WebVTT on the clock of the picture. Which tracks there are comes from the film itself;
//! one without any plays as it did.
use super::{
    Failure,
    tv_range_subtitles::{
        ContainerIndex, ContainerKind, ExpectedCodec, ExpectedEmbeddedTrack, RangeRead,
    },
};
use crate::{
    playing_tracks::{PlayingTrack, TrackId},
    srt, subtitle_format,
    subtitle_kind::{SubtitleKind, kind_of},
    subtitle_sidecars::Language,
    subtitle_text,
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// Seconds of one part. 6 s gives AVPlayer a ~6 s segment timeout; [`MAX_HOLD`] is statically
/// asserted to be at most one third of `PART` (<= 2 s) so AVPlayer never aborts a held request.
const PART: u32 = 6;
/// Parts ahead of current playback position allowed to read via Range before full Stream.srt arrives.
/// 1 part ahead = current + next (12 s); any held request is bounded by [`MAX_HOLD`].
const RANGE_WINDOW_AHEAD: u32 = 1;
/// Forward jump threshold (> 15 unread parts = > 90 s) that triggers one O(1) track re-selection
/// instead of letting AVPlayer drain hundreds of passed empty parts at ~20 ms/part.
const FORWARD_SEEK_RESET_PARTS: u32 = 15;
/// Debounce window to coalesce rapid seeks / scrubbing into a single re-selection on the final spot.
const SEEK_COALESCE: Duration = Duration::from_millis(100);
/// Grace window after a non-sequential `.vtt` seek request during which stale `currentTime()` polls
/// from the old position are ignored.
const NON_SEQ_SEEK_GRACE: Duration = Duration::from_millis(1500);
/// Single unconditional hold cap (1.0 s) for ALL subtitle requests (in-window, distant, paused,
/// backgrounded, or failed-extract). Statically asserted <= PART / 3 so AVPlayer never aborts.
const MAX_HOLD: Duration = Duration::from_millis(1000);
const _: () = assert!(
    MAX_HOLD.as_millis() * 3 <= (PART as u128) * 1000,
    "MAX_HOLD must be at most one third of PART"
);
const RANGE_BUDGET_WINDOW: Duration = Duration::from_secs(30);
const MAX_RANGE_BYTES_30S: u64 = 100 * 1024 * 1024;
const JUMP_LOOKBACK_SECONDS: f64 = 8.0;
const MAX_TRACKS: usize = 64;
/// Hard byte cap on the in-memory per-part Range cue cache (zero bytes written to disk).
const MAX_PART_CACHE_BYTES: usize = 4 * 1024 * 1024;
/// Brief wait for external or already-cached subtitles to arrive before serving the first part.
const WAIT_EXTERNAL: Duration = Duration::from_millis(500);
const WAIT_EMBEDDED_CACHE: Duration = Duration::from_millis(80);
/// AVPlayer asks for all parts of a film at once. A server that refuses is asked once for them.
const REFUSED: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Track {
    index: u32,
    name: String,
    language: Option<String>,
    kind: SubtitleKind,
    /// 0-based ordinal among embedded subtitle streams in the container, or `None` for external files.
    embedded_ordinal: Option<usize>,
}

/// A track of pictures. The server draws it into the film when it is chosen.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct Pictures {
    index: u32,
    name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Report {
    /// Tracks to choose from. One with only the foreign lines of a film is not among them.
    tracks: usize,
    /// Tracks with only the foreign lines of a film.
    forced: usize,
    /// Tracks that are pictures, which this player cannot show by itself.
    pictures: usize,
    /// Those of them that the server can draw into the film.
    picture_tracks: Vec<Pictures>,
    /// The text of a chosen track is on its way from the server.
    pub(super) loading: bool,
    /// The text of the track chosen last did not come.
    failed: bool,
    /// The text of the track chosen last came, and there is not one line in it.
    silent: bool,
    /// Goes up when a text comes for a track that has been answered without it. AVPlayer keeps
    /// the empty parts until the shell chooses nothing and then the same track again.
    late: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Clock {
    /// Fragmented MP4 counts from the start of the film.
    #[default]
    Film,
    /// The server's MPEG-TS is ten seconds ahead of it.
    TransportStream,
}

enum Text {
    Unasked,
    Asked,
    Here(Arc<Vec<srt::SrtCue>>),
    Failed(Instant),
}

#[derive(Default)]
struct Loads {
    texts: Vec<Text>,
    /// The tracks that have been answered without their text.
    empty: HashSet<usize>,
    /// Tracks that already served at least one real part via container Range extraction.
    range_ready: HashSet<usize>,
    /// Already-passed parts answered empty so AVPlayer can race forward on seek;
    /// seeking backward into one of these bumps `late` once so AVPlayer re-requests it.
    skipped_past: HashSet<(usize, u32)>,
    /// Tracks currently waiting on the 30 s Range byte budget until Stream.srt arrives.
    budget_waiting: HashSet<usize>,
    /// Bounded in-memory cache of Range-extracted cues per `(track, part)`.
    part_cache: HashMap<(usize, u32), Arc<Vec<srt::SrtCue>>>,
    part_order: VecDeque<(usize, u32)>,
    part_bytes: usize,
    /// Sliding 30-second window of `(timestamp, bytes_read)` for Range budget enforcement.
    range_budget_log: VecDeque<(Instant, u64)>,
    /// Last `(track, part)` requested by AVPlayer (used to distinguish a non-sequential seek
    /// from sequential VOD prefetching before `player.currentTime()` updates).
    last_asked: Option<(usize, u32)>,
    /// Target part and timestamp of the most recent non-sequential `.vtt` jump, used to ignore
    /// stale `currentTime()` polls from the pre-seek position until the player catches up.
    last_non_seq_jump: Option<(u32, Instant)>,
    last_part: Option<(usize, u32)>,
    /// When the first Range extraction started (for telemetry until full Stream.srt arrives).
    first_range_at: Option<Instant>,
    /// Debounced large forward jump waiting for rapid seeks to settle before bumping `late` once.
    pending_seek_reset: Option<Instant>,
    /// Cooldown for refreshing an on-screen part that was previously answered empty via `MAX_HOLD`.
    last_skipped_refresh: Option<Instant>,
    late: u32,
    last: Option<usize>,
    cancelled: bool,
}

enum IndexState {
    Unloaded,
    Loading,
    Ready(Arc<ContainerIndex>),
    Failed,
}

struct RangeSource {
    kind: ContainerKind,
    file_size: u64,
    read: RangeRead,
    /// Single-flight lock: at most one Range read in flight so video playback is never starved.
    range_lock: Mutex<()>,
    index: Mutex<IndexState>,
    index_cv: Condvar,
}

/// How long to wait for a text that the server still takes out of the film.
///
/// A gateway in front of the server gives up after a minute or so, and the server goes on. That
/// answer is no refusal: the same request a little later gets the text.
pub(super) struct Patience {
    /// An error after this much waiting came from a gateway. A server that refuses does so at once.
    held: Duration,
    pause: Duration,
    /// From the first request.
    total: Duration,
}

impl Patience {
    pub(super) const SERVER: Self = Self {
        held: Duration::from_secs(20),
        pause: Duration::from_secs(2),
        total: Duration::from_secs(900),
    };

    pub(super) fn read(
        &self,
        read: impl Fn() -> Result<Vec<u8>, Failure>,
        wanted: impl Fn() -> bool,
    ) -> Result<Vec<u8>, Failure> {
        let begun = Instant::now();
        loop {
            let asked = Instant::now();
            let text = read();
            let is_held = matches!(text, Err(Failure::Unavailable)) && asked.elapsed() >= self.held;
            if !is_held || begun.elapsed() >= self.total || !wanted() {
                return text;
            }
            std::thread::sleep(self.pause);
        }
    }
}

/// The renditions of one open film.
#[derive(Default)]
pub(super) struct Subtitles {
    source: String,
    tracks: Vec<Track>,
    expected_embedded: Vec<ExpectedEmbeddedTrack>,
    pictures: usize,
    picture_tracks: Vec<Pictures>,
    seconds: f64,
    clock: Clock,
    loads: Mutex<Loads>,
    text_cv: Condvar,
    range_source: Option<Arc<RangeSource>>,
    active_gen: AtomicU64,
    playback_part: AtomicU32,
    range_bytes_total: AtomicU64,
    range_bytes_over_budget: AtomicU64,
    range_reads_total: AtomicU64,
    #[cfg(test)]
    fake_clock_ms: Option<Arc<AtomicU64>>,
}

/// What a local name of the player stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asked {
    Playlist(usize),
    Part(usize, u32),
}

impl Subtitles {
    /// `source`: the edition of `PlaybackInfo` that plays. `id`: its checked name. `drawn`: the
    /// server draws a track into the film, and no other one belongs over it.
    pub(super) fn of(source: &Value, id: &str, clock: Clock, drawn: bool) -> Self {
        let seconds = source["RunTimeTicks"].as_u64().unwrap_or(0) as f64 / 1e7;
        let (tracks, expected_embedded, pictures, picture_tracks) = tracks(&source["MediaStreams"]);
        // The parts of a film of unknown length cannot be listed.
        let tracks = if !drawn && seconds > 0.0 && seconds < 360_000.0 {
            tracks
        } else {
            Vec::new()
        };
        let texts = tracks.iter().map(|_| Text::Unasked).collect();
        Self {
            source: id.to_owned(),
            tracks,
            expected_embedded,
            pictures,
            picture_tracks,
            seconds,
            clock,
            loads: Mutex::new(Loads {
                texts,
                ..Loads::default()
            }),
            text_cv: Condvar::new(),
            range_source: None,
            active_gen: AtomicU64::new(0),
            playback_part: AtomicU32::new(0),
            range_bytes_total: AtomicU64::new(0),
            range_bytes_over_budget: AtomicU64::new(0),
            range_reads_total: AtomicU64::new(0),
            #[cfg(test)]
            fake_clock_ms: None,
        }
    }

    #[cfg(test)]
    fn with_fake_clock(mut self, clock_ms: Arc<AtomicU64>) -> Self {
        self.fake_clock_ms = Some(clock_ms);
        self
    }

    fn elapsed_since(&self, start_real: Instant, start_fake_ms: u64) -> Duration {
        #[cfg(test)]
        if let Some(ref clk) = self.fake_clock_ms {
            return Duration::from_millis(
                clk.load(Ordering::Acquire).saturating_sub(start_fake_ms),
            );
        }
        let _ = start_fake_ms;
        start_real.elapsed()
    }

    fn fake_now_ms(&self) -> u64 {
        #[cfg(test)]
        if let Some(ref clk) = self.fake_clock_ms {
            return clk.load(Ordering::Acquire);
        }
        0
    }

    fn hold_wait_step(&self) -> Duration {
        #[cfg(test)]
        if self.fake_clock_ms.is_some() {
            return Duration::from_millis(2);
        }
        Duration::from_millis(150)
    }

    /// Update current video playback position and wake any held out-of-window subtitle request.
    /// Backward seeks into previously skipped parts bump `late` once; large forward jumps (> 15
    /// unread parts) are coalesced over [`SEEK_COALESCE`] and bump `late` once for the final spot.
    pub(super) fn set_playback_seconds(&self, seconds: f64) {
        if !seconds.is_finite() || seconds < 0.0 {
            return;
        }
        let part = (seconds / f64::from(PART)).floor() as u32;
        let mut loads = self.loads.lock().unwrap();
        if let Some((target, at)) = loads.last_non_seq_jump {
            if at.elapsed() < NON_SEQ_SEEK_GRACE {
                if part.abs_diff(target) <= 2 {
                    // Player caught up to the non-sequential seek target: clear grace and keep going.
                    loads.last_non_seq_jump = None;
                } else {
                    // Stale `currentTime()` poll from the old position before AVPlayer finished
                    // seeking: ignore so we neither revert `playback_part` nor bump a spurious `late`.
                    return;
                }
            } else {
                loads.last_non_seq_jump = None;
            }
        }
        let prev = self.playback_part.swap(part, Ordering::AcqRel);
        if prev != part {
            if let Some(track) = loads.last
                && !matches!(loads.texts[track], Text::Here(_))
            {
                let hit_skipped = loads.skipped_past.iter().any(|&(t, p)| {
                    t == track
                        && p >= part.saturating_sub(1)
                        && p <= part.saturating_add(RANGE_WINDOW_AHEAD)
                });
                if hit_skipped {
                    loads.skipped_past.retain(|&(t, _)| t != track);
                    loads.pending_seek_reset = None;
                    loads.late = loads.late.wrapping_add(1);
                } else if part < prev {
                    if (prev - part >= 2
                        && loads.range_ready.contains(&track)
                        && !loads.part_cache.contains_key(&(track, part)))
                        || loads.pending_seek_reset.is_some()
                    {
                        // Backward jump of >= 2 parts: coalesce one `late` re-selection so
                        // AVPlayer immediately requests `part`.
                        loads.pending_seek_reset = Some(Instant::now());
                    }
                } else if (part > prev.saturating_add(FORWARD_SEEK_RESET_PARTS)
                    && loads.range_ready.contains(&track)
                    && !loads.part_cache.contains_key(&(track, part)))
                    || loads.pending_seek_reset.is_some()
                {
                    loads.pending_seek_reset = Some(Instant::now());
                }
            }
            self.text_cv.notify_all();
        }
    }

    /// Attach an authenticated Range reader for the already-opened media source so embedded
    /// subtitles can be served in < 1 s before Jellyfin finishes full-file extraction.
    pub(super) fn with_range_reader(mut self, source: &Value, read: RangeRead) -> Self {
        let file_size = source["Size"].as_u64().unwrap_or(0);
        let has_embedded = self.tracks.iter().any(|t| t.embedded_ordinal.is_some());
        if has_embedded
            && file_size > 0
            && let Some(kind) = ContainerKind::of(source)
        {
            self.range_source = Some(Arc::new(RangeSource {
                kind,
                file_size,
                read,
                range_lock: Mutex::new(()),
                index: Mutex::new(IndexState::Unloaded),
                index_cv: Condvar::new(),
            }));
        }
        self
    }

    pub(super) fn can_prefetch_index(&self) -> bool {
        self.range_source.is_some()
    }

    pub(super) fn prefetch_index(&self, wanted: &dyn Fn() -> bool) {
        let _ = self.ensure_index(wanted);
    }

    pub(super) fn cancel(&self) {
        self.active_gen.fetch_add(1, Ordering::AcqRel);
        let mut loads = self.loads.lock().unwrap();
        loads.cancelled = true;
        self.text_cv.notify_all();
        if let Some(rs) = &self.range_source {
            let _g = rs.index.lock().unwrap();
            rs.index_cv.notify_all();
        }
    }

    fn ensure_index(&self, wanted: &dyn Fn() -> bool) -> Option<Arc<ContainerIndex>> {
        let rs = self.range_source.as_ref()?;
        let mut state = rs.index.lock().unwrap();
        loop {
            match &*state {
                IndexState::Ready(idx) => return Some(Arc::clone(idx)),
                IndexState::Failed => return None,
                IndexState::Loading => {
                    if !wanted() {
                        return None;
                    }
                    let (next, _) = rs
                        .index_cv
                        .wait_timeout(state, Duration::from_millis(50))
                        .unwrap();
                    state = next;
                }
                IndexState::Unloaded => {
                    if !wanted() {
                        return None;
                    }
                    *state = IndexState::Loading;
                    drop(state);
                    let loaded = {
                        let _guard = rs.range_lock.lock().unwrap();
                        ContainerIndex::load(rs.kind, rs.file_size, &rs.read, wanted)
                    };
                    let mut state = rs.index.lock().unwrap();
                    let out = match loaded {
                        Ok(idx) if idx.verify_tracks(&self.expected_embedded) => {
                            let idx = Arc::new(idx);
                            *state = IndexState::Ready(Arc::clone(&idx));
                            Some(idx)
                        }
                        Err(Failure::Unavailable) => {
                            // Transient network/pool error: leave Unloaded so the next part retries.
                            *state = IndexState::Unloaded;
                            None
                        }
                        _ => {
                            // Permanent container/verification failure: fall back to Stream.srt.
                            *state = if wanted() {
                                IndexState::Failed
                            } else {
                                IndexState::Unloaded
                            };
                            None
                        }
                    };
                    rs.index_cv.notify_all();
                    return out;
                }
            }
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub(super) fn report(&self) -> Report {
        let mut loads = self.loads.lock().unwrap();
        if let Some(at) = loads.pending_seek_reset
            && at.elapsed() >= SEEK_COALESCE
        {
            loads.pending_seek_reset = None;
            let play_part = self.playback_part.load(Ordering::Acquire);
            if let Some(track) = loads.last
                && !matches!(loads.texts[track], Text::Here(_))
                && loads.range_ready.contains(&track)
                && !loads.part_cache.contains_key(&(track, play_part))
            {
                loads.late = loads.late.wrapping_add(1);
            }
        }
        // If the part currently on screen was previously answered empty (e.g. after MAX_HOLD or
        // during pause), refresh immediately on the next caption poll instead of waiting up to 6 s
        // for the next part boundary tick.
        let play_part = self.playback_part.load(Ordering::Acquire);
        if let Some(track) = loads.last
            && !matches!(loads.texts[track], Text::Here(_))
            && loads.skipped_past.contains(&(track, play_part))
            && loads
                .last_skipped_refresh
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(1500))
        {
            loads.skipped_past.remove(&(track, play_part));
            loads.last_skipped_refresh = Some(Instant::now());
            loads.late = loads.late.wrapping_add(1);
        }
        let last_idx = loads.last;
        let last = last_idx.map(|track| &loads.texts[track]);
        let range_ready = last_idx.is_some_and(|track| loads.range_ready.contains(&track));
        let budget_waiting = last_idx.is_some_and(|track| loads.budget_waiting.contains(&track));
        let forced = self.tracks.iter().filter(|track| track.kind.forced).count();
        Report {
            tracks: self.tracks.len() - forced,
            forced,
            pictures: self.pictures,
            picture_tracks: self.picture_tracks.clone(),
            loading: matches!(last, Some(Text::Asked)) && (!range_ready || budget_waiting),
            failed: matches!(last, Some(Text::Failed(_))) && !range_ready,
            silent: matches!(last, Some(Text::Here(cues)) if cues.is_empty()),
            late: loads.late,
        }
    }

    /// The rows of a list outside the player, "Off" first. The names are those in the playlist.
    pub(super) fn rows(&self, film: &str) -> Vec<PlayingTrack> {
        let rows = self.tracks.iter().map(|track| {
            let (index, language) = (track.index, track.language.as_deref().unwrap_or(""));
            let id = TrackId::of(film, &format!("subtitles {index} {language}"));
            let name = track.name.clone();
            PlayingTrack { id, name }
        });
        let off = (!self.tracks.is_empty()).then(|| PlayingTrack {
            id: TrackId::of(film, "subtitles off"),
            name: "Off".to_owned(),
        });
        off.into_iter().chain(rows).collect()
    }

    /// What the viewer looks for in vain in that list.
    pub(super) fn note(&self) -> Option<String> {
        match (self.tracks.is_empty(), self.pictures) {
            (true, 0) => Some("None for this video".to_owned()),
            (true, _) => Some("Pictures only, which this player cannot show".to_owned()),
            (false, 0) => None,
            (false, 1) => Some("1 more is pictures, which this player cannot show".to_owned()),
            (false, n) => Some(format!(
                "{n} more are pictures, which this player cannot show"
            )),
        }
    }

    /// The lines of the master playlist. `prefix` is the local directory.
    pub(super) fn media(&self, prefix: &str) -> String {
        let mut lines = String::new();
        for (at, track) in self.tracks.iter().enumerate() {
            let yes = |on| if on { "YES" } else { "NO" };
            lines.push_str(&format!(
                "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"{}\",DEFAULT=NO,AUTOSELECT=YES,FORCED={}",
                track.name,
                yes(track.kind.forced)
            ));
            if let Some(language) = &track.language {
                lines.push_str(&format!(",LANGUAGE=\"{language}\""));
            }
            if track.kind.hearing_impaired {
                lines.push_str(
                    ",CHARACTERISTICS=\"public.accessibility.transcribes-spoken-dialog,\
                     public.accessibility.describes-music-and-sound\"",
                );
            }
            lines.push_str(&format!(",URI=\"{prefix}/subtitles-{at}.m3u8\"\n"));
        }
        lines
    }

    /// `name` without the local directory.
    pub(super) fn asked(&self, name: &str) -> Option<Asked> {
        let name = name.strip_prefix("subtitles-")?;
        let track = |text: &str| {
            text.parse::<usize>()
                .ok()
                .filter(|track| *track < self.tracks.len())
        };
        if let Some(at) = name.strip_suffix(".m3u8") {
            return track(at).map(Asked::Playlist);
        }
        let (at, part) = name.strip_suffix(".vtt")?.split_once('-')?;
        let part = part.parse().ok().filter(|part| *part < self.parts())?;
        Some(Asked::Part(track(at)?, part))
    }

    fn parts(&self) -> u32 {
        (self.seconds / f64::from(PART)).ceil() as u32
    }

    pub(super) fn playlist(&self, prefix: &str, track: usize) -> String {
        let mut list = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{PART}\n#EXT-X-MEDIA-SEQUENCE:0\n\
             #EXT-X-PLAYLIST-TYPE:VOD\n"
        );
        for part in 0..self.parts() {
            let length = (self.seconds - f64::from(part * PART)).min(f64::from(PART));
            list.push_str(&format!(
                "#EXTINF:{length:.3},\n{prefix}/subtitles-{track}-{part}.vtt\n"
            ));
        }
        list.push_str("#EXT-X-ENDLIST\n");
        list
    }

    /// The server's path to read now, for the first who asks for this track. Whoever gets it
    /// owes an answer to [`Self::arrived`]. A track that failed is asked for again when it is chosen
    /// again.
    pub(super) fn wanted(&self, item: uuid::Uuid, track: usize) -> Option<String> {
        let mut loads = self.loads.lock().unwrap();
        loads.last = Some(track);
        match loads.texts[track] {
            Text::Unasked => (),
            Text::Failed(at) if at.elapsed() >= REFUSED => (),
            Text::Failed(_) | Text::Asked | Text::Here(_) => return None,
        }
        loads.texts[track] = Text::Asked;
        Some(format!(
            "/Videos/{}/{}/Subtitles/{}/0/Stream.srt",
            item.simple(),
            self.source,
            self.tracks[track].index
        ))
    }

    /// The viewer chose a track. A text that was refused just now is asked for at once then; only the
    /// parts that AVPlayer asks for by itself wait for [`REFUSED`].
    pub(super) fn ask_again(&self) {
        for text in &mut self.loads.lock().unwrap().texts {
            if matches!(text, Text::Failed(_)) {
                *text = Text::Unasked;
            }
        }
    }

    pub(super) fn arrived(&self, track: usize, bytes: Result<Vec<u8>, Failure>) {
        let text = match bytes {
            // A track without a word is a track all the same.
            Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => Text::Here(Arc::default()),
            Ok(bytes) => {
                let text = subtitle_text::decode(&bytes);
                if super::subtitles::valid_srt(&text) {
                    let mut cues = srt::parse(Some(&text));
                    cues.retain(srt::SrtCue::has_time);
                    direct(&mut cues);
                    Text::Here(Arc::new(cues))
                } else {
                    Text::Failed(Instant::now())
                }
            }
            Err(_) => Text::Failed(Instant::now()),
        };
        let mut loads = self.loads.lock().unwrap();
        if matches!(text, Text::Here(_)) {
            loads.budget_waiting.remove(&track);
            loads.pending_seek_reset = None;
            let had_skipped = loads.skipped_past.iter().any(|&(t, _)| t == track);
            loads.skipped_past.retain(|&(t, _)| t != track);
            if loads.empty.remove(&track) || had_skipped {
                loads.late = loads.late.wrapping_add(1);
            }
            if let Some(started) = loads.first_range_at.take() {
                let bytes = self.range_bytes_total.load(Ordering::Relaxed);
                let over = self.range_bytes_over_budget.load(Ordering::Relaxed);
                let reads = self.range_reads_total.load(Ordering::Relaxed);
                eprintln!(
                    "okp-subtitles: full text arrived in {:.2}s (range_reads={reads}, range_bytes={bytes}, over_budget_bytes={over})",
                    started.elapsed().as_secs_f64()
                );
            }
            // Full text arrived: free any Range-cached parts for this track.
            loads.evict_track(track);
        }
        loads.texts[track] = text;
        self.text_cv.notify_all();
    }

    /// Serves one part, using the full text if ready, otherwise waiting briefly for a cached/external
    /// server reply, and using Range extraction for uncached embedded tracks within `[playback, playback+1]`.
    /// Out-of-window or budget-capped requests are held until playback approaches, full Stream.srt
    /// arrives, or the client disconnects / film closes (`!wanted()`).
    pub(super) fn part_or_range(
        &self,
        track: usize,
        part: u32,
        wanted: &dyn Fn() -> bool,
    ) -> Option<String> {
        // 1. Fast check: full text or RAM part cache already present.
        {
            let mut loads = self.loads.lock().unwrap();
            if let Text::Here(cues) = &loads.texts[track] {
                let cues = Arc::clone(cues);
                drop(loads);
                return Some(self.vtt(&cues, part));
            }
            if let Some(cues) = loads.part_cache.get(&(track, part)).cloned() {
                loads.last_asked = Some((track, part));
                drop(loads);
                return Some(self.vtt(&cues, part));
            }
        }

        // 2. Wait briefly for Jellyfin's full Stream.srt (wins in 10–50 ms for external & cached).
        // Skip the wait once Range has already proved this track is not in Jellyfin's cache.
        let embedded_ordinal = self.tracks[track].embedded_ordinal;
        let has_range = embedded_ordinal.is_some() && self.range_source.is_some();
        let already_missed_cache =
            has_range && self.loads.lock().unwrap().range_ready.contains(&track);
        let wait_limit = if already_missed_cache {
            Duration::ZERO
        } else if has_range {
            WAIT_EMBEDDED_CACHE
        } else {
            WAIT_EXTERNAL
        };
        if !wait_limit.is_zero() {
            let deadline = Instant::now() + wait_limit;
            let mut loads = self.loads.lock().unwrap();
            loop {
                if let Text::Here(cues) = &loads.texts[track] {
                    let cues = Arc::clone(cues);
                    drop(loads);
                    return Some(self.vtt(&cues, part));
                }
                if loads.cancelled || !wanted() {
                    return None;
                }
                if !matches!(loads.texts[track], Text::Asked) {
                    break;
                }
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let (next, timeout) = self
                    .text_cv
                    .wait_timeout(loads, rem.min(Duration::from_millis(25)))
                    .unwrap();
                loads = next;
                if timeout.timed_out() && Instant::now() >= deadline {
                    break;
                }
            }
        }

        // 3. Uncached embedded track: hold out-of-window / budget-capped parts until playback
        // approaches, full Stream.srt arrives, or client disconnects.
        if let (Some(ordinal), Some(rs)) = (embedded_ordinal, &self.range_source) {
            // Container index is film-wide: load once without tying to part generation.
            if let Some(idx) = self.ensure_index(wanted) {
                // If AVPlayer jumps non-sequentially (e.g. from part 34 straight to part 182 on a
                // seek before `player.currentTime()` updates), advance `playback_part` immediately
                // so the seek target is never deadlocked behind a stale `playback_part`.
                {
                    let mut loads = self.loads.lock().unwrap();
                    let jumped = loads
                        .last_asked
                        .is_some_and(|(lt, lp)| lt == track && part != lp && part != lp + 1);
                    loads.last_asked = Some((track, part));
                    if jumped {
                        loads.last_non_seq_jump = Some((part, Instant::now()));
                        self.playback_part.store(part, Ordering::Release);
                        self.text_cv.notify_all();
                    }
                }
                let direct_cues = idx.has_direct_cue_positions(ordinal);
                let budget_cap = range_budget_cap(rs.file_size);
                let est_part_bytes = if direct_cues {
                    4096
                } else if self.seconds > 0.0 {
                    // Cluster-only MKVs read whole clusters (~1.5x part size with alignment).
                    ((rs.file_size as f64) * (f64::from(PART) * 1.5 / self.seconds)).ceil() as u64
                } else {
                    0
                };
                let hold_started = Instant::now();
                let hold_started_fake = self.fake_now_ms();
                let mut released_empty = false;
                loop {
                    {
                        let mut loads = self.loads.lock().unwrap();
                        if let Text::Here(cues) = &loads.texts[track] {
                            let cues = Arc::clone(cues);
                            loads.budget_waiting.remove(&track);
                            drop(loads);
                            return Some(self.vtt(&cues, part));
                        }
                        if let Some(cues) = loads.part_cache.get(&(track, part)).cloned() {
                            drop(loads);
                            return Some(self.vtt(&cues, part));
                        }
                        if loads.cancelled || !wanted() {
                            loads.budget_waiting.remove(&track);
                            return None;
                        }
                        if !matches!(loads.texts[track], Text::Asked) {
                            break;
                        }
                        let play_part = self.playback_part.load(Ordering::Acquire);
                        if part < play_part.saturating_sub(1) {
                            // Already-passed part: answer empty immediately (0 Range bytes) so
                            // AVPlayer's sequential queue races straight to the current seek target.
                            loads.skipped_past.insert((track, part));
                            drop(loads);
                            return Some(self.vtt(&[], part));
                        }
                        let on_screen = part <= play_part;
                        let in_window = part <= play_part.saturating_add(RANGE_WINDOW_AHEAD);
                        let used_30s = loads.range_bytes_in_window(Instant::now());
                        // The cluster for the current on-screen position (`part <= play_part`) is
                        // always read (seeks have their own allowance); the 30 s 5% / 100 MiB
                        // budget restricts only ahead reads (`part > play_part`).
                        let within_budget = used_30s.saturating_add(est_part_bytes) <= budget_cap;
                        if on_screen || (in_window && within_budget) {
                            loads.budget_waiting.remove(&track);
                            break;
                        }
                        let held_for = self.elapsed_since(hold_started, hold_started_fake);
                        // Single unconditional hold limit (1.0 s <= PART / 3) for ALL requests:
                        // never stall playback or hit AVPlayer's segment abort timeout.
                        if held_for >= MAX_HOLD {
                            loads.skipped_past.insert((track, part));
                            if in_window || !loads.range_ready.contains(&track) {
                                released_empty = true;
                                break;
                            }
                            drop(loads);
                            return Some(self.vtt(&[], part));
                        }
                        let (next, _) = self
                            .text_cv
                            .wait_timeout(loads, self.hold_wait_step())
                            .unwrap();
                        drop(next);
                    }
                }
                if released_empty {
                    return Some(self.part(track, part));
                }

                let (generation, is_seq, prev_tail) = {
                    let mut loads = self.loads.lock().unwrap();
                    if let Text::Here(cues) = &loads.texts[track] {
                        let cues = Arc::clone(cues);
                        drop(loads);
                        return Some(self.vtt(&cues, part));
                    }
                    let is_seq = loads
                        .last_part
                        .is_some_and(|(lt, lp)| lt == track && (lp == part || lp + 1 == part));
                    let prev_tail = if is_seq && part > 0 {
                        loads.part_cache.get(&(track, part - 1)).cloned()
                    } else {
                        None
                    };
                    loads.last_part = Some((track, part));
                    let g = if is_seq {
                        self.active_gen.load(Ordering::Acquire)
                    } else {
                        self.active_gen.fetch_add(1, Ordering::AcqRel) + 1
                    };
                    (g, is_seq, prev_tail)
                };
                let still_wanted =
                    || wanted() && self.active_gen.load(Ordering::Acquire) == generation;
                let (from, to) = (f64::from(part * PART), f64::from((part + 1) * PART));
                let lookback_s = if is_seq && prev_tail.is_some() {
                    0.0
                } else if direct_cues {
                    JUMP_LOOKBACK_SECONDS
                } else {
                    // Cluster-only MKVs (no CueRelativePosition): read ONLY the cluster containing
                    // the target timestamp on seek so video never waits on multi-cluster reads.
                    0.0
                };
                let extracted = {
                    let _guard = rs.range_lock.lock().unwrap();
                    let cached = {
                        let loads = self.loads.lock().unwrap();
                        if let Text::Here(cues) = &loads.texts[track] {
                            Some(Arc::clone(cues))
                        } else {
                            loads.part_cache.get(&(track, part)).cloned()
                        }
                    };
                    if let Some(cues) = cached {
                        return Some(self.vtt(&cues, part));
                    }
                    idx.extract_window_all(ordinal, from, to, lookback_s, &rs.read, &still_wanted)
                };
                if let Ok(mut w) = extracted {
                    self.range_bytes_total
                        .fetch_add(w.bytes_read, Ordering::Relaxed);
                    self.range_reads_total.fetch_add(1, Ordering::Relaxed);
                    direct(&mut w.cues);
                    if let Some(prev) = prev_tail {
                        merge_tail(&mut w.cues, &prev, from);
                    }
                    let cues = Arc::new(w.cues);
                    let mut loads = self.loads.lock().unwrap();
                    let now = Instant::now();
                    let used_before = loads.range_bytes_in_window(now);
                    let over = used_before
                        .saturating_add(w.bytes_read)
                        .saturating_sub(budget_cap)
                        .min(w.bytes_read);
                    if over > 0 {
                        self.range_bytes_over_budget
                            .fetch_add(over, Ordering::Relaxed);
                    }
                    loads.first_range_at.get_or_insert(now);
                    loads.record_range_bytes(now, w.bytes_read);
                    loads.range_ready.insert(track);
                    loads.budget_waiting.remove(&track);
                    let cache_window =
                        |loads: &mut Loads, t: usize, all: &Arc<Vec<srt::SrtCue>>| {
                            let part_cues: Vec<srt::SrtCue> = all
                                .iter()
                                .filter(|c| c.start_seconds < to && c.end_seconds > from)
                                .cloned()
                                .collect();
                            loads.insert_part(t, part, Arc::new(part_cues));
                            if let Some(cov_end) = w.covered_end_s {
                                let mut ep = part + 1;
                                while f64::from((ep + 1) * PART) <= cov_end {
                                    let (ef, et) =
                                        (f64::from(ep * PART), f64::from((ep + 1) * PART));
                                    let slice: Vec<srt::SrtCue> = all
                                        .iter()
                                        .filter(|c| c.start_seconds < et && c.end_seconds > ef)
                                        .cloned()
                                        .collect();
                                    loads.insert_part(t, ep, Arc::new(slice));
                                    ep += 1;
                                }
                            }
                        };
                    cache_window(&mut loads, track, &cues);
                    for (sib_ord, mut sib_cues) in w.sibling_cues {
                        if let Some(sib_track) = self
                            .tracks
                            .iter()
                            .position(|t| t.embedded_ordinal == Some(sib_ord))
                        {
                            direct(&mut sib_cues);
                            if is_seq
                                && part > 0
                                && let Some(prev) =
                                    loads.part_cache.get(&(sib_track, part - 1)).cloned()
                            {
                                merge_tail(&mut sib_cues, &prev, from);
                            }
                            loads.range_ready.insert(sib_track);
                            let sib_arc = Arc::new(sib_cues);
                            cache_window(&mut loads, sib_track, &sib_arc);
                        }
                    }
                    drop(loads);
                    return Some(self.vtt(&cues, part));
                }
                // Failed extract_window on a track that already showed Range subtitles:
                // hold briefly (up to MAX_HOLD = 1.8 s) with loading state for Stream.srt, then
                // release empty with `empty` marked so the picture never stalls for 6 s.
                let mut loads = self.loads.lock().unwrap();
                if loads.range_ready.contains(&track) {
                    let err_hold = Instant::now();
                    loads.budget_waiting.insert(track);
                    loop {
                        if let Text::Here(cues) = &loads.texts[track] {
                            let cues = Arc::clone(cues);
                            loads.budget_waiting.remove(&track);
                            drop(loads);
                            return Some(self.vtt(&cues, part));
                        }
                        if loads.cancelled || !wanted() {
                            loads.budget_waiting.remove(&track);
                            return None;
                        }
                        if !matches!(loads.texts[track], Text::Asked)
                            || err_hold.elapsed() >= MAX_HOLD
                        {
                            loads.budget_waiting.remove(&track);
                            break;
                        }
                        let (next, _) = self
                            .text_cv
                            .wait_timeout(loads, Duration::from_millis(150))
                            .unwrap();
                        loads = next;
                    }
                }
            }
        }

        // 4. Fallback: serve empty VTT so AVPlayer never stalls; `late` refreshes when Stream.srt arrives.
        Some(self.part(track, part))
    }

    /// One part, without a line as long as the text is not there. An answer that waits or
    /// refuses would hold the film: AVPlayer shows no picture before it has the first part, and
    /// stops later when the text falls behind.
    pub(super) fn part(&self, track: usize, part: u32) -> String {
        let mut loads = self.loads.lock().unwrap();
        let cues = match &loads.texts[track] {
            Text::Here(cues) => Arc::clone(cues),
            Text::Unasked | Text::Asked | Text::Failed(_) => {
                loads.empty.insert(track);
                Arc::default()
            }
        };
        drop(loads);
        self.vtt(&cues, part)
    }

    fn vtt(&self, cues: &[srt::SrtCue], part: u32) -> String {
        let clock = match self.clock {
            Clock::Film => 0,
            Clock::TransportStream => 900_000,
        };
        let mut text = format!("WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:{clock},LOCAL:00:00:00.000\n\n");
        let (from, to) = (f64::from(part * PART), f64::from((part + 1) * PART));
        // One that goes on into the next part belongs to both, with the same times.
        for cue in cues
            .iter()
            .filter(|cue| cue.start_seconds < to && cue.end_seconds > from)
        {
            text.push_str(&format!(
                "{} --> {}\n{}\n\n",
                time(cue.start_seconds),
                time(cue.end_seconds),
                cue.lines
            ));
        }
        text
    }
}

fn range_budget_cap(file_size: u64) -> u64 {
    // At most 5% of file size and at most 100 MiB per 30 s window (for tiny test fixtures, allow
    // at least 1 MiB so synthetic unit tests can exercise multi-part playback).
    let five_percent = file_size / 20;
    five_percent.clamp(1024 * 1024, MAX_RANGE_BYTES_30S)
}

impl Loads {
    fn record_range_bytes(&mut self, now: Instant, bytes: u64) {
        self.prune_range_budget(now);
        self.range_budget_log.push_back((now, bytes));
    }

    fn range_bytes_in_window(&mut self, now: Instant) -> u64 {
        self.prune_range_budget(now);
        self.range_budget_log.iter().map(|&(_, b)| b).sum()
    }

    fn prune_range_budget(&mut self, now: Instant) {
        while let Some(&(at, _)) = self.range_budget_log.front() {
            if now.duration_since(at) > RANGE_BUDGET_WINDOW {
                self.range_budget_log.pop_front();
            } else {
                break;
            }
        }
    }

    fn cue_bytes(cues: &[srt::SrtCue]) -> usize {
        cues.iter()
            .map(|c| c.text.len() + c.lines.len() + std::mem::size_of::<srt::SrtCue>())
            .sum::<usize>()
            .max(64)
    }

    fn insert_part(&mut self, track: usize, part: u32, cues: Arc<Vec<srt::SrtCue>>) {
        let key = (track, part);
        if let Some(old) = self.part_cache.remove(&key) {
            self.part_bytes = self.part_bytes.saturating_sub(Self::cue_bytes(&old));
            self.part_order.retain(|k| k != &key);
        }
        let added = Self::cue_bytes(&cues);
        while self.part_bytes.saturating_add(added) > MAX_PART_CACHE_BYTES
            && let Some(oldest) = self.part_order.pop_front()
        {
            if let Some(evicted) = self.part_cache.remove(&oldest) {
                self.part_bytes = self.part_bytes.saturating_sub(Self::cue_bytes(&evicted));
            }
        }
        if added <= MAX_PART_CACHE_BYTES {
            self.part_bytes = self.part_bytes.saturating_add(added);
            self.part_cache.insert(key, cues);
            self.part_order.push_back(key);
        }
    }

    fn evict_track(&mut self, track: usize) {
        self.part_order.retain(|&(t, p)| {
            if t == track {
                if let Some(evicted) = self.part_cache.remove(&(t, p)) {
                    self.part_bytes = self.part_bytes.saturating_sub(Self::cue_bytes(&evicted));
                }
                false
            } else {
                true
            }
        });
    }
}

fn merge_tail(cues: &mut Vec<srt::SrtCue>, prev: &[srt::SrtCue], from_s: f64) {
    let mut added = false;
    for cue in prev.iter().filter(|c| c.end_seconds > from_s) {
        if !cues.iter().any(|c| {
            (c.start_seconds - cue.start_seconds).abs() < 0.001
                && (c.end_seconds - cue.end_seconds).abs() < 0.001
                && c.lines == cue.lines
        }) {
            cues.push(cue.clone());
            added = true;
        }
    }
    if added {
        cues.sort_by(|a, b| {
            a.start_seconds
                .total_cmp(&b.start_seconds)
                .then(a.end_seconds.total_cmp(&b.end_seconds))
        });
    }
}

fn time(seconds: f64) -> String {
    let millis = (seconds.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        millis / 3_600_000,
        millis / 60_000 % 60,
        millis / 1000 % 60,
        millis % 1000
    )
}

/// The text as WebVTT writes it, each line laid out from its own side. A player takes the side
/// from the first letter, and a Hebrew line can begin with a name in Latin letters. A file
/// typed for a player that knows only left to right keeps its order that way. In a track of
/// another language only a line that is mostly Hebrew begins at the right.
fn direct(cues: &mut [srt::SrtCue]) {
    let texts = || cues.iter().map(|cue| cue.lines.as_str());
    let reordered = subtitle_text::is_reordered_for_left_to_right(texts());
    let hebrew = subtitle_text::is_mostly_right_to_left(texts());
    for cue in cues {
        let lines = cue.lines.lines().map(|line| {
            let right = hebrew || subtitle_text::is_mostly_right_to_left([line]);
            let line = line
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            if subtitle_text::has_right_to_left(&line) {
                let side = if right && !reordered {
                    '\u{200f}'
                } else {
                    '\u{200e}'
                };
                format!("{side}{line}")
            } else {
                line
            }
        });
        cue.lines = lines.collect::<Vec<_>>().join("\n");
    }
}

/// `wanted`, if it is a track of pictures in this film. The number can come from an earlier look
/// at the film, and the server would draw whatever has it now.
pub(super) fn drawable(source: &Value, wanted: Option<u32>) -> Option<u32> {
    let (_, _, _, pictures) = tracks(&source["MediaStreams"]);
    wanted.filter(|wanted| pictures.iter().any(|track| track.index == *wanted))
}

/// The text tracks in the order of the film, how many are pictures, and those of them that have a
/// number of their own.
fn tracks(streams: &Value) -> (Vec<Track>, Vec<ExpectedEmbeddedTrack>, usize, Vec<Pictures>) {
    let rows = streams.as_array().map(Vec::as_slice).unwrap_or_default();
    let rows = rows.iter().filter(|row| row["Type"] == "Subtitle");
    let (mut tracks, mut pictures) = (Vec::<Track>::new(), 0);
    let mut expected_embedded = Vec::new();
    let (mut names, mut indices) = (HashSet::new(), HashSet::new());
    let (mut picture_tracks, mut picture_names) = (Vec::<Pictures>::new(), HashSet::new());
    let mut embedded_sub_ordinal = 0_usize;
    for row in rows {
        let is_external = row["IsExternal"] == true;
        let codec = row["Codec"].as_str();
        let is_picture =
            row["IsTextSubtitleStream"] == false || subtitle_format::is_image_subtitle(codec);
        let code = row["Language"].as_str().unwrap_or("");
        let language = Language::of_code(code);
        let this_embedded_ordinal = if is_external {
            None
        } else {
            let ord = embedded_sub_ordinal;
            embedded_sub_ordinal += 1;
            expected_embedded.push(ExpectedEmbeddedTrack {
                codec: ExpectedCodec::of_jellyfin(codec, is_picture),
                language: language.map(|l| l.tag().to_owned()),
            });
            Some(ord)
        };
        pictures += usize::from(is_picture);
        let Some(index) = row["Index"].as_u64().and_then(|n| u32::try_from(n).ok()) else {
            continue;
        };
        // Two of one number: which one the server would send is not known.
        if !indices.insert(index) {
            tracks.retain(|track| track.index != index);
            picture_tracks.retain(|track| track.index != index);
            continue;
        }
        let said = row["Title"].as_str();
        // Not an address and not the name of a file.
        let title = super::subtitles::shown_title(row).map(plain);
        let kind = kind_of(
            SubtitleKind {
                forced: row["IsForced"] == true,
                hearing_impaired: row["IsHearingImpaired"] == true,
            },
            said,
        );
        let mut name = match (language, title) {
            (Some(language), Some(title)) if title.contains(language.name()) => title,
            (Some(language), Some(title)) => format!("{} · {title}", language.name()),
            (Some(language), None) => language.name().to_owned(),
            (None, Some(title)) => title,
            (None, None) => "Subtitles".to_owned(),
        };
        if kind.hearing_impaired && !kind_of(SubtitleKind::default(), Some(&name)).hearing_impaired
        {
            name.push_str(" · SDH");
        }
        if kind.forced && !kind_of(SubtitleKind::default(), Some(&name)).forced {
            name.push_str(" · Forced");
        }
        let names = if is_picture {
            &mut picture_names
        } else {
            &mut names
        };
        // The names of a group differ, or the player shows one of the tracks.
        let (base, mut count) = (name.clone(), 1);
        while !names.insert(name.clone()) {
            count += 1;
            name = format!("{base} {count}");
        }
        if is_picture {
            if picture_tracks.len() < MAX_TRACKS {
                picture_tracks.push(Pictures { index, name });
            }
        } else if tracks.len() < MAX_TRACKS {
            tracks.push(Track {
                index,
                name,
                language: language.map(|language| language.tag().to_owned()),
                kind,
                embedded_ordinal: this_embedded_ordinal,
            });
        }
    }
    (tracks, expected_embedded, pictures, picture_tracks)
}

/// A title that fits into a quoted attribute and into a menu.
pub(super) fn plain(title: &str) -> String {
    let title: String = title
        .chars()
        .map(|c| match c {
            '"' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .take(80)
        .collect();
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn film(streams: Value) -> Subtitles {
        let source = json!({"RunTimeTicks": 1_250_000_000_u64, "MediaStreams": streams});
        Subtitles::of(&source, "edition", Clock::Film, false)
    }

    fn one(srt: &str) -> Subtitles {
        let film = film(json!([{"Type":"Subtitle","Index":3,"Codec":"subrip","Language":"heb"}]));
        film.wanted(uuid::Uuid::nil(), 0).unwrap();
        film.arrived(0, Ok(srt.as_bytes().to_vec()));
        film
    }

    /// The viewer comes back to a track some time after it failed.
    fn later(film: &Subtitles) {
        let mut loads = film.loads.lock().unwrap();
        assert!(matches!(loads.texts[0], Text::Failed(_)));
        loads.texts[0] = Text::Failed(Instant::now().checked_sub(REFUSED).unwrap());
    }

    fn part(film: &Subtitles, part: u32) -> String {
        film.part(0, part)
    }

    #[test]
    fn the_menu_has_the_text_tracks_of_the_film_and_counts_the_pictures() {
        let film = film(json!([
            {"Type":"Video","Index":0,"Codec":"hevc"},
            {"Type":"Subtitle","Index":2,"Codec":"subrip","Language":"rus","Title":"Forced","IsForced":false},
            {"Type":"Subtitle","Index":3,"Codec":"ass","Language":"rus","Title":"Full \"A\"\n"},
            {"Type":"Subtitle","Index":4,"Codec":"PGSSUB","Language":"eng"},
            {"Type":"Subtitle","Index":5,"Codec":"mov_text","Language":"iw"},
            {"Type":"Subtitle","Index":6,"Codec":"subrip","Language":"eng","IsHearingImpaired":true},
            {"Type":"Subtitle","Index":7,"Codec":"subrip","Language":"heb"},
            {"Type":"Subtitle","Index":8,"Codec":"subrip","Language":"\",URI=\"x"},
        ]));
        let media = film.media("/p");
        let lines: Vec<_> = media.lines().collect();
        let start = "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=";
        assert_eq!(
            lines[..4],
            [
                format!(
                    "{start}\"Russian · Forced\",DEFAULT=NO,AUTOSELECT=YES,FORCED=YES,LANGUAGE=\"ru\",URI=\"/p/subtitles-0.m3u8\""
                ),
                format!(
                    "{start}\"Russian · Full 'A'\",DEFAULT=NO,AUTOSELECT=YES,FORCED=NO,LANGUAGE=\"ru\",URI=\"/p/subtitles-1.m3u8\""
                ),
                format!(
                    "{start}\"Hebrew\",DEFAULT=NO,AUTOSELECT=YES,FORCED=NO,LANGUAGE=\"he\",URI=\"/p/subtitles-2.m3u8\""
                ),
                format!(
                    "{start}\"English · SDH\",DEFAULT=NO,AUTOSELECT=YES,FORCED=NO,LANGUAGE=\"en\",CHARACTERISTICS=\"public.accessibility.transcribes-spoken-dialog,public.accessibility.describes-music-and-sound\",URI=\"/p/subtitles-3.m3u8\""
                ),
            ]
        );
        assert!(lines[4].contains("NAME=\"Hebrew 2\""));
        assert!(lines[5].contains("NAME=\"Subtitles\"") && !lines[5].contains("LANGUAGE"));
        assert_eq!((film.report().tracks, film.report().pictures), (5, 1));
    }

    #[test]
    fn a_film_without_text_or_of_unknown_length_offers_nothing() {
        for streams in [
            Value::Null,
            json!([]),
            json!([{"Type":"Subtitle","Index":1,"Codec":"dvd_subtitle"}]),
            json!([{"Type":"Subtitle","Index":1,"Codec":"subrip"},{"Type":"Subtitle","Index":1,"Codec":"ass"}]),
        ] {
            assert!(film(streams).is_empty());
        }
        let source = json!({"MediaStreams":[{"Type":"Subtitle","Index":1,"Codec":"subrip"}]});
        assert!(Subtitles::of(&source, "edition", Clock::Film, false).is_empty());
    }

    #[test]
    fn the_parts_cover_the_film_and_a_line_across_two_is_in_both() {
        let source = json!({"RunTimeTicks": 75_000_000_u64, "MediaStreams": [{"Type":"Subtitle","Index":3,"Codec":"subrip","Language":"heb"}]});
        let film = Subtitles::of(&source, "edition", Clock::Film, false);
        film.wanted(uuid::Uuid::nil(), 0).unwrap();
        film.arrived(
            0,
            Ok(
                b"1\n00:00:00,500 --> 00:00:01,000\none\n\n2\n00:00:02,500 --> 00:00:04,000\n<i>two</i> & <b>three\n\n3\n00:00:06,500 --> 00:00:07,200\nlast\n"
                    .to_vec(),
            ),
        );
        let list = film.playlist("/p", 0);
        let lengths: Vec<_> = list.lines().filter(|l| l.starts_with("#EXTINF")).collect();
        assert_eq!(
            lengths,
            ["#EXTINF:3.000,", "#EXTINF:3.000,", "#EXTINF:1.500,"]
        );
        assert!(list.contains("/p/subtitles-0-2.vtt\n#EXT-X-ENDLIST"));
        assert_eq!(film.asked("subtitles-0.m3u8"), Some(Asked::Playlist(0)));
        assert_eq!(film.asked("subtitles-0-2.vtt"), Some(Asked::Part(0, 2)));
        for name in [
            "subtitles-1.m3u8",
            "subtitles-0-3.vtt",
            "subtitles-0-x.vtt",
            "master.m3u8",
        ] {
            assert_eq!(film.asked(name), None, "{name}");
        }
        let across = "00:00:02.500 --> 00:00:04.000\ntwo &amp; three\n\n";
        assert_eq!(
            part(&film, 0),
            format!(
                "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:0,LOCAL:00:00:00.000\n\n00:00:00.500 --> 00:00:01.000\none\n\n{across}"
            )
        );
        assert!(part(&film, 1).ends_with(&format!("\n\n{across}")));
        assert!(part(&film, 2).contains("last"));
    }

    /// Where in the film a player shows the first line of a part. It lays the text on the
    /// clock of the picture: a segment that begins at `film` seconds is stamped `film + ahead`.
    fn shown_at(part: &str, ahead: f64) -> f64 {
        let map = part.lines().nth(1).unwrap();
        let (ticks, local) = map
            .strip_prefix("X-TIMESTAMP-MAP=MPEGTS:")
            .unwrap()
            .split_once(',')
            .unwrap();
        assert_eq!(local, "LOCAL:00:00:00.000");
        let line = part.lines().find(|line| line.contains(" --> ")).unwrap();
        let clock = line.split(' ').next().unwrap();
        let start = clock
            .split(':')
            .fold(0.0, |sum, n| sum * 60.0 + n.parse::<f64>().unwrap());
        start + ticks.parse::<f64>().unwrap() / 90_000.0 - ahead
    }

    /// Jellyfin 12.4 stamps copied MP4 segments with the time in the film and MPEG-TS ones ten
    /// seconds later, at the start of a film as well as in the middle: 0 and 826.784 against
    /// 10 and 611.083 for a segment that the playlist puts at 601.083.
    #[test]
    fn a_line_is_shown_when_it_is_said_from_the_start_after_a_jump_and_opened_in_the_middle() {
        let streams = json!([{"Type":"Subtitle","Index":1,"Codec":"subrip"}]);
        let source = json!({"RunTimeTicks":72_000_000_000_u64,"MediaStreams":streams});
        let srt = "1\n00:00:05,250 --> 00:00:07,000\nfirst\n\n\
                   2\n00:20:03,500 --> 00:20:05,000\nafter a jump\n\n\
                   3\n01:30:30,125 --> 01:30:32,000\nlate\n";
        for (clock, ahead) in [(Clock::Film, 0.0), (Clock::TransportStream, 10.0)] {
            let film = Subtitles::of(&source, "edition", clock, false);
            film.arrived(0, Ok(srt.as_bytes().to_vec()));
            // The player asks for the part of the place where it is, and for no other.
            for said in [5430.125, 5.25, 1203.5] {
                let part = part(&film, (said / f64::from(PART)) as u32);
                let shown = shown_at(&part, ahead);
                assert!((shown - said).abs() < 0.001, "{clock:?} {said} {shown}");
            }
        }
    }

    #[test]
    fn hebrew_is_laid_out_from_the_right_also_after_a_latin_name() {
        let film = one(
            "1\n00:00:01,000 --> 00:00:02,000\nDavid, איפה היית?\nOK.\n\n2\n00:00:03,000 --> 00:00:04,000\nלא יודע.\n",
        );
        let text = part(&film, 0);
        assert!(
            text.contains("\n\u{200f}David, איפה היית?\nOK.\n"),
            "{text}"
        );
        let film = one(
            "1\n00:00:01,000 --> 00:00:02,000\n?איפה היית\n\n2\n00:00:03,000 --> 00:00:04,000\n.לא יודע\n",
        );
        assert!(part(&film, 0).contains("\n\u{200e}?איפה היית\n"));
    }

    #[test]
    fn a_hebrew_word_does_not_turn_an_english_line_around() {
        let film = one(
            "1\n00:00:01,000 --> 00:00:02,000\nThe word שלום means peace.\nשלום is a word.\nHe said:\nמה שלומך היום, Dan?\n& & לך\n",
        );
        let text = part(&film, 0);
        assert!(
            text.contains(
                "\n\u{200e}The word שלום means peace.\n\u{200e}שלום is a word.\nHe said:\n\u{200f}מה שלומך היום, Dan?\n\u{200f}&amp; &amp; לך\n"
            ),
            "{text}"
        );
        // A long name does not turn a Hebrew line around either.
        let film = one(
            "1\n00:00:01,000 --> 00:00:02,000\nChristopher, בוא!\nאני לא יודע איפה הוא.\nDavid.\n",
        );
        let text = part(&film, 0);
        assert!(
            text.contains("\n\u{200f}Christopher, בוא!\n\u{200f}אני לא יודע איפה הוא.\nDavid.\n"),
            "{text}"
        );
    }

    #[test]
    fn a_track_for_the_foreign_lines_is_offered_but_is_not_a_choice() {
        let film = film(json!([
            {"Type":"Subtitle","Index":2,"Codec":"subrip","Language":"eng","IsForced":true},
            {"Type":"Subtitle","Index":3,"Codec":"PGSSUB","Language":"eng"},
        ]));
        let media = film.media("/p");
        assert!(media.contains("FORCED=YES") && media.contains("NAME=\"English · Forced\""));
        let report = film.report();
        assert_eq!((report.tracks, report.forced, report.pictures), (0, 1, 1));
    }

    #[test]
    fn pictures_have_names_to_choose_from_and_only_they_can_be_drawn() {
        let source = json!({"RunTimeTicks": 1_250_000_000_u64, "MediaStreams": [
            {"Type":"Subtitle","Index":2,"Codec":"subrip","Language":"eng"},
            {"Type":"Subtitle","Index":5,"Codec":"PGSSUB","Language":"eng"},
            {"Type":"Subtitle","Index":6,"Codec":"PGSSUB","Language":"eng"},
            {"Type":"Subtitle","Index":7,"Codec":"PGSSUB","Language":"rus","Title":"Full"},
            {"Type":"Subtitle","Index":8,"Codec":"PGSSUB","Language":"heb"},
            {"Type":"Subtitle","Index":8,"Codec":"DVDSUB","Language":"fre"},
        ]});
        let report = Subtitles::of(&source, "edition", Clock::Film, false).report();
        assert_eq!((report.tracks, report.pictures), (1, 5));
        // The text track of the same language takes no name away from them.
        assert_eq!(
            json!(report)["pictureTracks"],
            json!([
                {"index":5,"name":"English"},
                {"index":6,"name":"English 2"},
                {"index":7,"name":"Russian · Full"},
            ])
        );
        for (wanted, drawn) in [
            (Some(5), Some(5)),
            (Some(2), None),
            (Some(8), None),
            (Some(9), None),
            (None, None),
        ] {
            assert_eq!(drawable(&source, wanted), drawn, "{wanted:?}");
        }
        // No text goes over a film that has one drawn into it.
        let drawn = Subtitles::of(&source, "edition", Clock::Film, true);
        assert!(drawn.is_empty() && drawn.media("/p").is_empty());
        assert_eq!(drawn.report().picture_tracks.len(), 3);
    }

    #[test]
    fn a_gateway_that_gives_up_first_does_not_lose_the_text() {
        let patience = Patience {
            held: Duration::from_millis(20),
            pause: Duration::ZERO,
            total: Duration::from_secs(60),
        };
        let asked = std::cell::Cell::new(0);
        // `slow` requests are held and then refused, as by a gateway. The next one has the answer.
        let read = |slow: u32, then: fn() -> Result<Vec<u8>, Failure>| {
            asked.set(0);
            let text = patience.read(
                || {
                    asked.set(asked.get() + 1);
                    if asked.get() <= slow {
                        std::thread::sleep(patience.held);
                        return Err(Failure::Unavailable);
                    }
                    then()
                },
                || asked.get() < 5,
            );
            (text.ok(), asked.get())
        };
        assert_eq!(
            read(2, || Ok(b"text".to_vec())),
            (Some(b"text".to_vec()), 3)
        );
        assert_eq!(
            read(0, || Err(Failure::Denied)),
            (None, 1),
            "a refusal is told"
        );
        assert_eq!(read(1, || Err(Failure::Denied)), (None, 2));
        assert_eq!(
            read(99, || Ok(Vec::new())),
            (None, 5),
            "the film was closed"
        );
        let over = Patience {
            total: Duration::ZERO,
            ..patience
        };
        let once = over.read(
            || {
                std::thread::sleep(over.held);
                Err(Failure::Unavailable)
            },
            || true,
        );
        assert!(once.is_err(), "not for ever");
    }

    #[test]
    fn a_text_that_is_late_or_refused_is_told_and_asked_for_again() {
        let film = film(json!([{"Type":"Subtitle","Index":3,"Codec":"subrip"}]));
        let id = uuid::Uuid::nil();
        assert_eq!(
            film.wanted(id, 0).as_deref(),
            Some("/Videos/00000000000000000000000000000000/edition/Subtitles/3/0/Stream.srt")
        );
        assert!(film.report().loading);
        assert_eq!(film.wanted(id, 0), None, "one request is enough");
        let empty = part(&film, 0);
        assert!(empty.starts_with("WEBVTT") && !empty.contains("-->"));
        film.arrived(0, Ok(b"<html>no</html>".to_vec()));
        assert!(film.report().failed && !film.report().loading);
        assert_eq!(film.wanted(id, 0), None, "not once for each part");
        film.ask_again();
        assert!(!film.report().failed);
        assert!(film.wanted(id, 0).is_some(), "the viewer does not wait");
        film.ask_again();
        assert_eq!(film.wanted(id, 0), None, "one request is enough");
        film.arrived(0, Err(Failure::Unavailable));
        assert_eq!(film.wanted(id, 0), None, "the parts wait again");
        later(&film);
        assert!(film.wanted(id, 0).is_some());
        film.arrived(0, Err(Failure::Unavailable));
        assert_eq!(film.report().late, 0, "nothing to read again");
        later(&film);
        assert!(film.wanted(id, 0).is_some());
        film.arrived(0, Ok(b"1\n00:00:01,000 --> 00:00:02,000\nhere\n".to_vec()));
        assert!(part(&film, 0).contains("here"));
        assert!(!film.report().failed && !film.report().loading && !film.report().silent);
        assert_eq!(film.report().late, 1, "the player still has the empty part");
        // Nobody speaks in it. That is no failure.
        let silent = one("\n");
        assert!(part(&silent, 0).starts_with("WEBVTT"));
        assert_eq!(silent.report().late, 0, "nobody was answered without it");
        assert!(silent.report().silent && !silent.report().failed);
    }

    #[test]
    fn range_fast_path_serves_first_part_without_waiting_for_full_srt_and_switches_seamlessly() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mkv = Arc::new(
            super::super::tv_range_subtitles::tests::build_synthetic_mkv("S_TEXT/UTF8", false),
        );
        let range_calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&range_calls);
        let mkv_ref = Arc::clone(&mkv);
        let reader: RangeRead = Arc::new(move |from, to| {
            calls_ref.fetch_add(1, Ordering::Relaxed);
            mkv_ref
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });

        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 1_200_000_000_u64,
            "MediaStreams": [
                {"Type": "Video", "Index": 0, "Codec": "h264"},
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let film = Subtitles::of(&source, "edition", Clock::Film, false)
            .with_range_reader(&source, reader);
        film.prefetch_index(&|| true);

        // Simulate Jellyfin's slow full Stream.srt in flight (Asked, not yet Here).
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());
        assert!(film.report().loading);

        // Part 1 (3..6s) arrives immediately via Range with exact cue and clears `loading`.
        film.set_playback_seconds(3.0);
        let vtt1 = film.part_or_range(0, 1, &|| true).unwrap();
        assert!(
            vtt1.contains("00:00:04.500 --> 00:00:07.500\nLine one\nLine two"),
            "{vtt1}"
        );
        assert!(
            !film.report().loading,
            "loading clears once Range serves cues"
        );

        // Part 2 (6..9s, spanning boundary cue) also has the exact same cue via tail carry-over.
        let vtt2 = film.part_or_range(0, 2, &|| true).unwrap();
        assert!(
            vtt2.contains("00:00:04.500 --> 00:00:07.500\nLine one\nLine two"),
            "{vtt2}"
        );

        // Seek to middle (part 20 = 60..63s) works immediately via Range once playback moves there.
        film.set_playback_seconds(60.0);
        let vtt20 = film.part_or_range(0, 20, &|| true).unwrap();
        assert!(
            vtt20.contains("00:01:01.250 --> 00:01:03.500\nMiddle line"),
            "{vtt20}"
        );

        // Full Stream.srt finally arrives in background: seamless switch, late stays 0, zero extra Range calls.
        let full_srt = "1\n00:00:04,500 --> 00:00:07,500\nLine one\nLine two\n\n2\n00:01:01,250 --> 00:01:03,500\nMiddle line\n";
        film.arrived(0, Ok(full_srt.as_bytes().to_vec()));
        assert_eq!(
            film.report().late,
            0,
            "no flicker/re-select when Range already served cues"
        );
        let calls_before = range_calls.load(Ordering::Relaxed);
        let vtt20_after = film.part_or_range(0, 20, &|| true).unwrap();
        assert_eq!(
            vtt20_after, vtt20,
            "seamless parity between Range and full SRT"
        );
        assert_eq!(range_calls.load(Ordering::Relaxed), calls_before);
    }

    #[test]
    fn variant_a_holds_distant_parts_caps_bytes_and_releases_on_playback_or_close() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

        let mkv = Arc::new(
            super::super::tv_range_subtitles::tests::build_synthetic_mkv("S_TEXT/UTF8", false),
        );
        let bytes_read = Arc::new(AtomicU64::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let mkv_ref = Arc::clone(&mkv);
        let bytes_ref = Arc::clone(&bytes_read);
        let in_ref = Arc::clone(&in_flight);
        let max_ref = Arc::clone(&max_in_flight);
        let reader: RangeRead = Arc::new(move |from, to| {
            let cur = in_ref.fetch_add(1, Ordering::SeqCst) + 1;
            max_ref.fetch_max(cur, Ordering::SeqCst);
            let res = mkv_ref
                .get(from as usize..to as usize)
                .map(|s| {
                    bytes_ref.fetch_add(s.len() as u64, Ordering::Relaxed);
                    s.to_vec()
                })
                .ok_or(Failure::InvalidReply);
            in_ref.fetch_sub(1, Ordering::SeqCst);
            res
        });

        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 1_200_000_000_u64,
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let film = Arc::new(
            Subtitles::of(&source, "edition", Clock::Film, false)
                .with_range_reader(&source, reader),
        );
        film.prefetch_index(&|| true);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());

        // Simulated sequential AVPlayer: requests parts 0..22 one after another.
        let got_parts = Arc::new(Mutex::new(Vec::<(u32, String)>::new()));
        let film_c = Arc::clone(&film);
        let got_c = Arc::clone(&got_parts);
        let player = std::thread::spawn(move || {
            for p in 0..22 {
                let Some(vtt) = film_c.part_or_range(0, p, &|| true) else {
                    break;
                };
                got_c.lock().unwrap().push((p, vtt));
            }
        });

        // At playback_part=0, ONLY parts 0 and 1 are served; part 2 is held (no eager scan).
        std::thread::sleep(Duration::from_millis(250));
        {
            let got = got_parts.lock().unwrap();
            assert_eq!(got.len(), 2, "only current + 1 ahead served: {got:?}");
            assert!(got[1].1.contains("Line one\nLine two"));
        }
        assert_eq!(max_in_flight.load(Ordering::SeqCst), 1);
        assert_eq!(film.report().late, 0, "no re-selection needed in Variant A");

        // Advance playback to 60s (part 20) -> releases parts up to 21 without Stream.srt!
        film.set_playback_seconds(60.0);
        std::thread::sleep(Duration::from_millis(300));
        {
            let got = got_parts.lock().unwrap();
            assert!(
                got.len() >= 21,
                "advancing playback releases held parts: {}",
                got.len()
            );
            assert!(got[20].1.contains("Middle line"));
        }
        assert_eq!(film.report().late, 0);

        // Close film -> releases any held thread immediately.
        film.cancel();
        player.join().unwrap();
        assert!(bytes_read.load(Ordering::Relaxed) <= MAX_RANGE_BYTES_30S);
    }

    #[test]
    fn video_prefetch_ahead_does_not_skip_subtitles_at_current_playback_position() {
        // Real playback is at 60 s (part 10), even if AVPlayer has prefetched video segments
        // 60 s ahead to 120 s (part 20): part 10 must still deliver its real cue, never empty.
        let mkv = Arc::new(
            super::super::tv_range_subtitles::tests::build_synthetic_mkv("S_TEXT/UTF8", false),
        );
        let mkv_ref = Arc::clone(&mkv);
        let reader: RangeRead = Arc::new(move |from, to| {
            mkv_ref
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });
        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 1_800_000_000_u64,
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let film = Subtitles::of(&source, "edition", Clock::Film, false)
            .with_range_reader(&source, reader);
        film.prefetch_index(&|| true);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());

        // Playback is reported by VideoRunner at 60 s (part 20); video proxy no longer overwrites
        // playback_part from prefetched video segments.
        film.set_playback_seconds(60.0);
        let vtt20 = film.part_or_range(0, 20, &|| true).unwrap();
        assert!(
            vtt20.contains("00:01:01.250 --> 00:01:03.500\nMiddle line"),
            "part 20 must not be skipped when real playback is at 60s: {vtt20}"
        );
    }

    #[test]
    fn broken_container_falls_back_cleanly_to_full_srt() {
        let bad: RangeRead = Arc::new(|_, _| Ok(vec![0xde, 0xad, 0xbe, 0xef]));
        let source = json!({
            "Container": "mkv",
            "Size": 1024_u64,
            "RunTimeTicks": 120_000_000_u64,
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let film =
            Subtitles::of(&source, "edition", Clock::Film, false).with_range_reader(&source, bad);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());
        let empty = film.part_or_range(0, 0, &|| true).unwrap();
        assert!(empty.starts_with("WEBVTT") && !empty.contains("-->"));
        // When Stream.srt arrives, `late` increments so AVPlayer refreshes.
        film.arrived(
            0,
            Ok(b"1\n00:00:01,000 --> 00:00:02,000\nfallback\n".to_vec()),
        );
        assert_eq!(film.report().late, 1);
    }

    #[test]
    fn forward_seek_over_15_parts_triggers_one_late_while_30s_jump_and_playback_trigger_none() {
        let mkv = Arc::new(
            super::super::tv_range_subtitles::tests::build_synthetic_mkv("S_TEXT/UTF8", false),
        );
        let mkv_ref = Arc::clone(&mkv);
        let reader: RangeRead = Arc::new(move |from, to| {
            mkv_ref
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });
        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 72_000_000_000_u64, // 2 hours
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let film = Subtitles::of(&source, "edition", Clock::Film, false)
            .with_range_reader(&source, reader);
        film.prefetch_index(&|| true);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());
        let _ = film.part_or_range(0, 0, &|| true).unwrap();
        assert_eq!(film.report().late, 0);

        // Normal sequential playback: 0 -> 1 -> 2 -> 3 => 0 late.
        for s in [6.0, 12.0, 18.0] {
            film.set_playback_seconds(s);
        }
        std::thread::sleep(Duration::from_millis(140));
        assert_eq!(film.report().late, 0, "normal playback must not bump late");

        // 30-second forward jump (5 parts <= 15) => 0 late.
        film.set_playback_seconds(48.0);
        std::thread::sleep(Duration::from_millis(140));
        assert_eq!(film.report().late, 0, "30s jump must not bump late");

        // 1.5-hour forward jump (part 8 -> part 900, > 15 parts) => exactly 1 late after coalesce.
        film.set_playback_seconds(5400.0);
        assert_eq!(
            film.report().late,
            0,
            "debounce must hold until SEEK_COALESCE elapses"
        );
        std::thread::sleep(Duration::from_millis(140));
        assert_eq!(film.report().late, 1, "1.5h jump must trigger one late");
        // Calling report() again must not double-increment.
        assert_eq!(film.report().late, 1);
    }

    #[test]
    fn five_rapid_forward_jumps_coalesce_into_single_late() {
        let mkv = Arc::new(
            super::super::tv_range_subtitles::tests::build_synthetic_mkv("S_TEXT/UTF8", false),
        );
        let mkv_ref = Arc::clone(&mkv);
        let reader: RangeRead = Arc::new(move |from, to| {
            mkv_ref
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });
        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 72_000_000_000_u64,
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let film = Subtitles::of(&source, "edition", Clock::Film, false)
            .with_range_reader(&source, reader);
        film.prefetch_index(&|| true);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());
        let _ = film.part_or_range(0, 0, &|| true).unwrap();

        // Five rapid jumps 20 ms apart: must coalesce into ONE late for the final position.
        for s in [600.0, 1200.0, 1800.0, 2400.0, 3000.0] {
            film.set_playback_seconds(s);
            std::thread::sleep(Duration::from_millis(20));
            assert_eq!(film.report().late, 0);
        }
        std::thread::sleep(Duration::from_millis(140));
        assert_eq!(
            film.report().late,
            1,
            "five rapid jumps must produce exactly one late"
        );
    }

    #[test]
    fn track_switch_after_cluster_scan_costs_zero_extra_range_bytes() {
        use super::super::tv_range_subtitles::tests::build_two_track_mkv_no_rel_pos;
        let mkv = Arc::new(build_two_track_mkv_no_rel_pos());
        let reads = Arc::new(AtomicU64::new(0));
        let mkv_ref = Arc::clone(&mkv);
        let reads_ref = Arc::clone(&reads);
        let reader: RangeRead = Arc::new(move |from, to| {
            reads_ref.fetch_add(1, Ordering::Relaxed);
            mkv_ref
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });
        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 1_200_000_000_u64,
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 2, "Codec": "subrip", "Language": "eng", "IsExternal": false},
                {"Type": "Subtitle", "Index": 3, "Codec": "subrip", "Language": "rus", "IsExternal": false}
            ]
        });
        let film = Subtitles::of(&source, "edition", Clock::Film, false)
            .with_range_reader(&source, reader);
        film.prefetch_index(&|| true);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());
        let vtt_en = film.part_or_range(0, 0, &|| true).unwrap();
        assert!(vtt_en.contains("Hello"));
        let reads_after_en = reads.load(Ordering::Relaxed);

        // Switch to track 1 (Russian) at the same part: must hit part_cache with 0 extra Range reads!
        assert!(film.wanted(uuid::Uuid::nil(), 1).is_some());
        let vtt_ru = film.part_or_range(1, 0, &|| true).unwrap();
        assert!(vtt_ru.contains("Привет"));
        assert_eq!(
            reads.load(Ordering::Relaxed),
            reads_after_en,
            "track switch on already-scanned cluster must cost 0 extra Range reads"
        );
    }

    #[test]
    fn budget_checked_before_ahead_read_and_never_blocks_on_screen_part() {
        let mkv = Arc::new(
            super::super::tv_range_subtitles::tests::build_synthetic_mkv("S_TEXT/UTF8", false),
        );
        let mkv_ref = Arc::clone(&mkv);
        let reader: RangeRead = Arc::new(move |from, to| {
            mkv_ref
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });
        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 1_200_000_000_u64,
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let film = Arc::new(
            Subtitles::of(&source, "edition", Clock::Film, false)
                .with_range_reader(&source, reader),
        );
        film.prefetch_index(&|| true);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());
        // Exhaust the 30 s budget completely before asking for part 0 (on-screen) and part 1 (ahead).
        {
            let mut loads = film.loads.lock().unwrap();
            loads.record_range_bytes(Instant::now(), MAX_RANGE_BYTES_30S);
        }
        // Part 1 is on-screen (play_part == 1, 3..6s): must NOT be blocked by budget!
        film.set_playback_seconds(3.0);
        let vtt1 = film.part_or_range(0, 1, &|| true).unwrap();
        assert!(vtt1.contains("Line one\nLine two"));
        assert!(film.range_bytes_over_budget.load(Ordering::Relaxed) > 0);

        // Part 2 is ahead (part > play_part): must be held while over budget until cancelled.
        let film_c = Arc::clone(&film);
        let served_ahead = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let served_ref = Arc::clone(&served_ahead);
        let t = std::thread::spawn(move || {
            if film_c.part_or_range(0, 2, &|| true).is_some() {
                served_ref.store(true, Ordering::SeqCst);
            }
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !served_ahead.load(Ordering::SeqCst),
            "ahead part must be held when budget is exhausted"
        );
        film.cancel();
        t.join().unwrap();
    }

    #[test]
    fn backward_seek_into_unvisited_part_while_future_part_held_triggers_one_late() {
        let mkv = Arc::new(
            super::super::tv_range_subtitles::tests::build_synthetic_mkv("S_TEXT/UTF8", false),
        );
        let mkv_ref = Arc::clone(&mkv);
        let reader: RangeRead = Arc::new(move |from, to| {
            mkv_ref
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });
        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 12_000_000_000_u64, // 20 min
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let film = Subtitles::of(&source, "edition", Clock::Film, false)
            .with_range_reader(&source, reader);
        film.prefetch_index(&|| true);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());
        // Start playback at 900s (part 300) — parts 0..299 were never visited (not in skipped_past).
        film.set_playback_seconds(900.0);
        let _ = film.part_or_range(0, 300, &|| true).unwrap();
        assert_eq!(film.report().late, 0);

        // Seek backward to 200s (part 66): must coalesce into ONE late (~100ms).
        film.set_playback_seconds(200.0);
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(
            film.report().late,
            1,
            "backward seek >= 2 parts into unvisited part must trigger one late"
        );
        assert_eq!(film.report().late, 1);
    }

    #[test]
    fn non_sequential_part_request_breaks_stale_playback_part_deadlock() {
        let mkv = Arc::new(
            super::super::tv_range_subtitles::tests::build_synthetic_mkv("S_TEXT/UTF8", false),
        );
        let mkv_ref = Arc::clone(&mkv);
        let reader: RangeRead = Arc::new(move |from, to| {
            mkv_ref
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });
        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 12_000_000_000_u64, // 20 min
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let film = Arc::new(
            Subtitles::of(&source, "edition", Clock::Film, false)
                .with_range_reader(&source, reader),
        );
        film.prefetch_index(&|| true);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());
        // Playing at part 0, AVPlayer requested part 0.
        film.set_playback_seconds(0.0);
        let _ = film.part_or_range(0, 0, &|| true).unwrap();

        // AVPlayer seeks straight to part 20 (60s) BEFORE `player.currentTime()` updates
        // `playback_part` (still stale at 0): must NOT deadlock; must serve part 20 immediately!
        let t0 = Instant::now();
        let vtt20 = film.part_or_range(0, 20, &|| true).unwrap();
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "non-sequential seek target must not be held behind stale playback_part"
        );
        assert!(vtt20.contains("Middle line"));

        // Sequential ahead scan after part 20: part 21 is allowed (+1), part 22 MUST still be held!
        let _ = film.part_or_range(0, 21, &|| true).unwrap();
        let film_c = Arc::clone(&film);
        let served22 = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let served_ref = Arc::clone(&served22);
        let h = std::thread::spawn(move || {
            if film_c.part_or_range(0, 22, &|| true).is_some() {
                served_ref.store(true, Ordering::SeqCst);
            }
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !served22.load(Ordering::SeqCst),
            "sequential part 22 (> 20 + 1) must still be held by Variant A"
        );
        film.cancel();
        h.join().unwrap();
    }

    #[test]
    fn non_sequential_seek_ignores_stale_old_position_poll_with_zero_spurious_late() {
        let mkv = Arc::new(
            super::super::tv_range_subtitles::tests::build_synthetic_mkv("S_TEXT/UTF8", false),
        );
        let mkv_ref = Arc::clone(&mkv);
        let reads = Arc::new(AtomicU64::new(0));
        let reads_ref = Arc::clone(&reads);
        let reader: RangeRead = Arc::new(move |from, to| {
            reads_ref.fetch_add(1, Ordering::Relaxed);
            mkv_ref
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });
        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 12_000_000_000_u64, // 20 min
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let film = Subtitles::of(&source, "edition", Clock::Film, false)
            .with_range_reader(&source, reader);
        film.prefetch_index(&|| true);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());
        film.set_playback_seconds(0.0);
        let _ = film.part_or_range(0, 0, &|| true).unwrap();

        // 1. AVPlayer jumps straight to part 20 (60s) before `player.currentTime()` updates.
        let reads_before = reads.load(Ordering::Relaxed);
        let vtt20 = film.part_or_range(0, 20, &|| true).unwrap();
        assert!(vtt20.contains("Middle line"));
        let reads_after_20 = reads.load(Ordering::Relaxed);
        assert!(reads_after_20 > reads_before);

        // 2. Stale poll arrives with old position (0.0s, part 0), then real new position (60.0s, part 20).
        film.set_playback_seconds(0.0);
        film.set_playback_seconds(60.0);
        std::thread::sleep(Duration::from_millis(130));

        // 3. Part 20 served from cache (0 extra reads), NO spurious `late`, NO parts between 0..20 marked empty.
        let vtt20_again = film.part_or_range(0, 20, &|| true).unwrap();
        assert!(vtt20_again.contains("Middle line"));
        assert_eq!(reads.load(Ordering::Relaxed), reads_after_20);
        assert_eq!(
            film.report().late,
            0,
            "stale old-position poll after non-sequential seek must not bump late"
        );
        assert!(
            film.loads.lock().unwrap().skipped_past.is_empty(),
            "parts between old and new position must not be marked empty"
        );
    }

    #[test]
    fn held_in_window_part_releases_empty_within_max_hold_and_marks_late_on_full_srt() {
        let mkv = Arc::new(
            super::super::tv_range_subtitles::tests::build_synthetic_mkv("S_TEXT/UTF8", false),
        );
        let mkv_ref = Arc::clone(&mkv);
        let reader: RangeRead = Arc::new(move |from, to| {
            mkv_ref
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });
        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 1_200_000_000_u64,
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let film = Subtitles::of(&source, "edition", Clock::Film, false)
            .with_range_reader(&source, reader);
        film.prefetch_index(&|| true);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());
        {
            let mut loads = film.loads.lock().unwrap();
            loads.record_range_bytes(Instant::now(), MAX_RANGE_BYTES_30S);
        }
        let _ = film.part_or_range(0, 0, &|| true).unwrap();
        // Part 1 is in_window (play_part + 1) and over budget: must release empty within ~1.8 s
        // instead of waiting 6 s, and mark empty so Stream.srt bumps `late`.
        let t0 = Instant::now();
        let vtt1 = film.part_or_range(0, 1, &|| true).unwrap();
        let elapsed = t0.elapsed();
        assert!(vtt1.starts_with("WEBVTT") && !vtt1.contains("-->"));
        assert!(
            elapsed >= Duration::from_millis(1600) && elapsed < Duration::from_millis(3000),
            "in-window hold must release around MAX_HOLD (1.8 s), got {elapsed:?}"
        );
        film.arrived(
            0,
            Ok(b"1\n00:00:07,000 --> 00:00:09,000\nfull srt\n".to_vec()),
        );
        assert_eq!(film.report().late, 1);
    }

    #[test]
    fn pause_3_and_10_minutes_with_fake_clock_never_holds_past_limit_and_resumes_cleanly() {
        let mkv = Arc::new(
            super::super::tv_range_subtitles::tests::build_synthetic_mkv("S_TEXT/UTF8", false),
        );
        let mkv_ref = Arc::clone(&mkv);
        let reads = Arc::new(AtomicU64::new(0));
        let reads_ref = Arc::clone(&reads);
        let reader: RangeRead = Arc::new(move |from, to| {
            reads_ref.fetch_add(1, Ordering::Relaxed);
            mkv_ref
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });
        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 12_000_000_000_u64, // 20 min
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let fake_ms = Arc::new(AtomicU64::new(0));
        let film = Arc::new(
            Subtitles::of(&source, "edition", Clock::Film, false)
                .with_range_reader(&source, reader)
                .with_fake_clock(Arc::clone(&fake_ms)),
        );
        film.prefetch_index(&|| true);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());
        // Playing at part 0 & 1 (0..6s), both cached.
        let _ = film.part_or_range(0, 0, &|| true).unwrap();
        let vtt1 = film.part_or_range(0, 1, &|| true).unwrap();
        assert!(vtt1.contains("Line one\nLine two"));
        let reads_before_pause = reads.load(Ordering::Relaxed);
        let bytes_before_pause = film.range_bytes_total.load(Ordering::Relaxed);

        // Simulate 3-minute pause (180 s) then 10-minute pause (600 s) with AVPlayer sequentially
        // requesting distant parts 2, 3, 4... Every single request must return empty at 3.8 s (< 6 s)
        // with ZERO Range reads so AVPlayer never aborts or kills the stream.
        let step_ms = MAX_HOLD.as_millis() as u64;
        let mut p = 2_u32;
        let mut empty_releases = 0_u32;
        for (pause_label, pause_ms) in [("3 min", 180_000_u64), ("10 min", 600_000_u64)] {
            let mut elapsed_ms = 0_u64;
            while elapsed_ms < pause_ms {
                let f = Arc::clone(&film);
                let clk = Arc::clone(&fake_ms);
                let part_req = p;
                let h = std::thread::spawn(move || f.part_or_range(0, part_req, &|| true));
                std::thread::sleep(Duration::from_millis(4));
                clk.fetch_add(step_ms, Ordering::AcqRel);
                let res = h.join().unwrap().expect("must return VTT, not None");
                assert!(res.starts_with("WEBVTT"), "{pause_label} part {p}");
                if !res.contains("-->") {
                    empty_releases += 1;
                }
                elapsed_ms += step_ms;
                p += 1;
            }
            assert_eq!(
                reads.load(Ordering::Relaxed),
                reads_before_pause,
                "{pause_label} pause must perform 0 Range reads"
            );
            assert_eq!(
                film.range_bytes_total.load(Ordering::Relaxed),
                bytes_before_pause
            );
        }
        assert!(
            empty_releases >= 100,
            "3+10 min pause must exercise MAX_DISTANT_HOLD empty releases: {empty_releases}"
        );

        // Resume playback: cached part 1 comes from part_cache with 0 extra reads; advancing to
        // part 20 (which was released empty during pause and recorded in skipped_past) bumps `late`.
        let vtt1_cached = film.part_or_range(0, 1, &|| true).unwrap();
        assert_eq!(vtt1_cached, vtt1);
        assert_eq!(reads.load(Ordering::Relaxed), reads_before_pause);

        film.set_playback_seconds(60.0);
        assert_eq!(
            film.report().late,
            1,
            "resuming into skipped distant part must bump late once"
        );
        let vtt20 = film.part_or_range(0, 20, &|| true).unwrap();
        assert!(vtt20.contains("Middle line"));
    }

    #[test]
    fn seek_during_pause_and_pause_right_after_seek_never_stall_and_deliver_lines() {
        let mkv = Arc::new(
            super::super::tv_range_subtitles::tests::build_synthetic_mkv("S_TEXT/UTF8", false),
        );
        let mkv_ref = Arc::clone(&mkv);
        let reader: RangeRead = Arc::new(move |from, to| {
            mkv_ref
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });
        let source = json!({
            "Container": "mkv",
            "Size": mkv.len() as u64,
            "RunTimeTicks": 12_000_000_000_u64,
            "MediaStreams": [
                {"Type": "Subtitle", "Index": 1, "Codec": "subrip", "Language": "eng", "IsExternal": false}
            ]
        });
        let fake_ms = Arc::new(AtomicU64::new(0));
        let film = Arc::new(
            Subtitles::of(&source, "edition", Clock::Film, false)
                .with_range_reader(&source, reader)
                .with_fake_clock(Arc::clone(&fake_ms)),
        );
        film.prefetch_index(&|| true);
        assert!(film.wanted(uuid::Uuid::nil(), 0).is_some());
        let _ = film.part_or_range(0, 0, &|| true).unwrap();
        let _ = film.part_or_range(0, 1, &|| true).unwrap();

        // 1. Pause at part 0: part 2 times out at 3.8 s.
        let step_ms = MAX_HOLD.as_millis() as u64;
        {
            let f = Arc::clone(&film);
            let h = std::thread::spawn(move || f.part_or_range(0, 2, &|| true));
            std::thread::sleep(Duration::from_millis(4));
            fake_ms.fetch_add(step_ms, Ordering::AcqRel);
            let vtt2 = h.join().unwrap().unwrap();
            assert!(!vtt2.contains("-->"));
        }

        // 2. Seek DURING pause to 60s (part 20): non-sequential request delivers real cue immediately!
        let vtt20 = film.part_or_range(0, 20, &|| true).unwrap();
        assert!(vtt20.contains("Middle line"));
        let _ = film.part_or_range(0, 21, &|| true).unwrap();

        // 3. Pause RIGHT AFTER seek: distant part 22 must also release at 3.8 s (< 6 s), never hang.
        {
            let f = Arc::clone(&film);
            let h = std::thread::spawn(move || f.part_or_range(0, 22, &|| true));
            std::thread::sleep(Duration::from_millis(4));
            fake_ms.fetch_add(step_ms, Ordering::AcqRel);
            let vtt22 = h.join().unwrap().unwrap();
            assert!(!vtt22.contains("-->"));
        }

        // 4. Resume after post-seek pause: advancing to part 21 refreshes part 22 via one `late`.
        film.set_playback_seconds(63.0);
        assert_eq!(film.report().late, 1);
    }
}

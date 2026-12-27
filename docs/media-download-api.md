# Media download and replay-cache API

Issue #785 introduces one native, cancellable full-media download seam. The
cache is its first caller; explicit user-owned Save in #794 is the second. The
downloader does not know whether the replay-cache setting is enabled and never
places user saves in cache ownership.

The portable request and event contract is in
`rust/crates/okp-core/src/media_download.rs`:

```rust
pub struct DownloadJobId(pub u64);

pub enum DownloadPurpose {
    ReplayCache,
    UserSave,
}

pub enum DownloadContainer {
    Preserve,
    Matroska,
}

pub struct DownloadTarget {
    pub staging_directory: PathBuf,
    pub file_stem: String,
}

pub struct MediaDownloadRequest {
    pub source_url: String,
    pub target: DownloadTarget,
    pub purpose: DownloadPurpose,
    pub container: DownloadContainer,
    pub max_bytes: u64,
    pub format_selector: Option<String>,
    pub ffmpeg_location: Option<PathBuf>,
}

impl MediaDownloadRequest {
    pub fn public_vod(
        source_url: impl Into<String>,
        target: DownloadTarget,
        purpose: DownloadPurpose,
        container: DownloadContainer,
        max_bytes: u64,
    ) -> Result<Self, DownloadRejection>;
}

pub enum MediaDownloadEvent {
    Started { job_id: DownloadJobId },
    Progress(MediaDownloadProgress),
    Terminal {
        job_id: DownloadJobId,
        outcome: MediaDownloadOutcome,
    },
}
```

`MediaDownloadProgress` carries downloaded bytes and an optional total.
`MediaDownloadOutcome::Completed(DownloadedMedia)` carries the actual completed
path, byte length, and lowercase extension. Other terminal outcomes are
`Cancelled`, `Rejected(DownloadRejection)`, and `Failed { message }`. Every
accepted job produces exactly one terminal event.

The implementation is `MediaDownloadJob` in
`rust/crates/okp-session/src/media_download.rs`. One object is one download:

```rust
impl MediaDownloadJob {
    pub fn start(
        job_id: DownloadJobId,
        request: MediaDownloadRequest,
        executable: PathBuf,
        notify: Notify,
    ) -> io::Result<Self>;
    pub fn cancel(&self) -> bool;
    pub fn drain_events(&self) -> Vec<MediaDownloadEvent>;
    pub fn shutdown(&mut self);
}
```

`start_with_js_runtime` also takes the `yt-dlp` options of the player's own
JavaScript runtime. The download runs on its own thread and calls `notify`
after each event. It runs an external `yt-dlp` without its configuration or a
browser's cookies, rejects live and playlist downloads, and limits staged
bytes. Save never signs in. The replay cache and transcription may try the
user's own YouTube cookies as the last step. Cancelling, shutting down or
dropping the job ends the whole yt-dlp/ffmpeg process group. The caller owns
the staging directory and removes it.

The replay cache does not use `MediaDownloadJob`, but runs the same download
code from `rust/crates/okp-session/src/replay_cache.rs`. The files and their
index belong to `ReplayCache` in `rust/crates/okp-core/src/replay_cache.rs`:

- `begin_download_for_format` opens a staging directory. Its byte limit is the
  capacity (5 GiB by default) less pinned and staged files.
- `commit_with_metadata_and_companions` is the only way into the cache. It
  checks the staged files, evicts the oldest unused entries as needed, moves
  the files in and saves the index.
- `pin_for_verification`, then `verify_pinned_candidate` and
  `confirm_verified`, give a checked copy to play or save. A missing, changed or
  damaged file is a miss, and the caller falls back to the original URL. The pin
  protects the file from eviction and clearing while it is in use.

For Save #794, first ask the native destination picker for the final target.
Then either acquire and copy a completed cache hit while holding its pin, or
submit a `DownloadPurpose::UserSave` request. Use `Preserve` when the chosen
destination is based on a metadata probe, or `Matroska` to guarantee `.mkv`.
The Save caller moves the successful staged file to the user destination; it
must not commit it to the `ReplayCache`, so the result is never
evictable. An existing cached MP4 retains `.mp4`; changing only its filename to
`.mkv` is not a valid save.

## A Save during the cache's own download

A Save of the video the replay cache is downloading joins that download (#812).
`SessionReplayCache::share_download(original_url, format_selector)` gives a
`SharedReplayDownload` when both the address and the selector are the same, and
`SessionSaveVideo::prepare_sharing` takes it. The native chooser opens at once and
suggests `.mkv`, as for every video that is not cached yet.

- The cache owns the download and drains its events. It passes progress and the
  outcome on, a finished file as a pinned entry.
- A Save that is cancelled or dismissed gives up its place; the cache goes on.
- Until the viewer has confirmed a destination the download is the cache's alone: it
  makes way for playback and stops with the cache, and the Save then downloads by
  itself. From the confirmation on it goes on for the Save and does not make way.
- A cache that is then turned off, cancelled or made private hands the download over
  with its staging directory. The Save alone ends it, and the file never enters the
  cache.
- A failure of the shared download, and a shared copy that is refused by playback or
  damaged, make the Save start one download of its own to the same destination. A
  missing tool, DRM, a live stream and a playlist fail at once: they would again.
- The cache keeps the container of the page. The Save makes the `.mkv` of it with
  ffmpeg, without encoding, in its own folder beside the destination. If ffmpeg cannot,
  the chooser opens again with the real suffix. If the disk is full or gone, it asks
  for another place and keeps `.mkv`.

A download that was started with the viewer's cookies is never shared: Save does not
use them, and a private session has to end it.

A Save that begins in a private session never joins. A download the cache has set
aside for playback is not running and is not joined either, and the cache does not
join a download a Save started.

## GTK caller integration

`PlayerState.replay_cache` is the shared `ReplayCacheRuntime`. Call
`state.replay_cache.acquire(original_url, format_selector.as_deref())` for an
`Option<AcquiredReplay>` with shared pin accounting. Never open a second store
for Save. Obtain the selector from
`playlist_ops::configured_url_load_options(&state.settings, original_url)`.
Assign its `ytdl_format().map(str::to_owned)` to the public request field
`format_selector` after the existing `public_vod` constructor. The default is
`None`. A changed selector misses the retained URL entry; only the latest
completed selection for that original URL is retained.

Save obtains/pins an available cache file before the destination chooser so it
can suggest the actual container extension. Only a confirmed chooser may start
a new UserSave download. In a private session Save skips cache lookup and
metadata persistence, using its independent downloader and selected file only.

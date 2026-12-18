//! One normal quit, one subsequent launch. The caller owns private mode,
//! resume preferences, explicit launch arguments and starting paused.
use crate::playlist::{Playlist, PlaylistItem, RepeatMode};
use crate::playlist_library::PlaylistSource;
use crate::youtube_access::YoutubeVideo;
use serde::{Deserialize, Serialize, de};
use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

const STATE: &str = "queue-resume.json";
const LOCAL_VERSION: u32 = 1;
const MIXED_VERSION: u32 = 2;
const WATCH: &str = "https://www.youtube.com/watch?v=";
const MAX_ENTRIES: usize = 10_000;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;
// Same start-time range as url_start.
const MAX_SECONDS: f64 = 10_000_000.0;

/// The working order, including duplicates and Play Next insertions.
#[derive(Clone, Debug, PartialEq)]
pub struct ResumeQueue {
    pub entries: Vec<Entry>,
    /// Zero-based occurrence in `entries`.
    pub index: usize,
    /// Seconds into the current file.
    pub position: f64,
    /// Older documents have no playback override and use the profile defaults.
    pub playback: Option<Playback>,
}

/// Local files use the original bare path representation. A video has
/// exactly one field, never a URL, title, profile or decoder handoff.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Entry {
    Local(PathBuf),
    YouTube(Video),
}

/// Only capture and the bounded reader can create a video. This keeps
/// restoration infallible after validating the selected file on the worker.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Video {
    youtube_id: String,
}

impl Video {
    fn capture(url: &str) -> Option<Self> {
        if url.len() > MAX_PATH_BYTES || !share_parameters_only(url) {
            return None;
        }
        let page = YoutubeVideo::from_page(url, None, None)?;
        Some(Self {
            youtube_id: page.page_url.strip_prefix(WATCH)?.to_owned(),
        })
    }

    fn page(&self) -> String {
        format!("{WATCH}{}", self.youtube_id)
    }
}

// Discard ordinary share parameters. Unknown fields can change the
// meaning of a request or carry a signature, so reject the whole row.
fn share_parameters_only(url: &str) -> bool {
    let (address, fragment) = url.split_once('#').unwrap_or((url, ""));
    if !fragment.is_empty() {
        let Some(time) = fragment.strip_prefix("t=") else {
            return false;
        };
        if time.contains(',') || crate::url_start::parse_start_time(time).is_none() {
            return false;
        }
    }
    address.split_once('?').is_none_or(|(_, query)| {
        query.split('&').all(|pair| {
            let Some((key, value)) = pair.split_once('=') else {
                return false;
            };
            if value.is_empty() {
                return false;
            }
            match key {
                "t" | "start" => {
                    !value.contains(',') && crate::url_start::parse_start_time(value).is_some()
                }
                "index" => value.bytes().all(|b| b.is_ascii_digit()),
                "v" | "list" | "si" | "feature" => value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
                _ => false,
            }
        })
    })
}

/// Forgetting a video must also cover the same page queued under a share link.
pub fn contains_source(list: &Playlist, source: &PlaylistItem) -> bool {
    if list.items().contains(source) {
        return true;
    }
    let PlaylistItem::Url(url) = source else {
        return false;
    };
    let Some(removed) = YoutubeVideo::from_page(url, None, None) else {
        return false;
    };
    list.items().iter().any(|item| {
        matches!(item, PlaylistItem::Url(page) if YoutubeVideo::from_page(page, None, None)
            .is_some_and(|video| video.page_url == removed.page_url))
    })
}

impl Entry {
    pub fn local_path(&self) -> Option<&Path> {
        match self {
            Self::Local(path) => Some(path),
            Self::YouTube(_) => None,
        }
    }

    fn capture(item: &PlaylistItem) -> Option<Self> {
        match item {
            PlaylistItem::Local(path) => Some(Self::Local(path.clone())),
            PlaylistItem::Url(url) => Video::capture(url).map(Self::YouTube),
        }
    }

    fn into_item(self) -> PlaylistItem {
        match self {
            Self::Local(path) => PlaylistItem::Local(path),
            Self::YouTube(video) => PlaylistItem::Url(video.page()),
        }
    }
}

// Avoid buffering arbitrary nested JSON while trying untagged alternatives.
impl<'de> Deserialize<'de> for Entry {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Row;
        impl<'de> de::Visitor<'de> for Row {
            type Value = Entry;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a local path or YouTube video ID")
            }

            fn visit_str<E: de::Error>(self, path: &str) -> Result<Entry, E> {
                Ok(Entry::Local(path.into()))
            }

            fn visit_map<M: de::MapAccess<'de>>(self, map: M) -> Result<Entry, M::Error> {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct StoredId {
                    youtube_id: String,
                }
                let StoredId { youtube_id } =
                    StoredId::deserialize(de::value::MapAccessDeserializer::new(map))?;
                let video = Video { youtube_id };
                // A suffix on a valid ID must invalidate the entire document.
                if video.youtube_id.len() != 11
                    || YoutubeVideo::from_page(&video.page(), Some(&video.youtube_id), None)
                        .is_none()
                {
                    return Err(de::Error::custom("invalid video ID"));
                }
                Ok(Entry::YouTube(video))
            }
        }
        deserializer.deserialize_any(Row)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Playback {
    repeat: RepeatMode,
    auto_advance: bool,
    /// Empty for natural order, otherwise a permutation of occurrence indices.
    #[serde(deserialize_with = "read_entries")]
    order: Vec<usize>,
}

impl Playback {
    fn valid(&self, len: usize) -> bool {
        if self.order.is_empty() {
            return true;
        }
        let mut seen = vec![false; len];
        self.order.len() == len
            && self
                .order
                .iter()
                .all(|&i| i < len && !std::mem::replace(&mut seen[i], true))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document<'a> {
    version: u32,
    #[serde(deserialize_with = "read_paths")]
    paths: Cow<'a, [Entry]>,
    index: usize,
    position: f64,
    current: Fingerprint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    playback: Option<Playback>,
}

// Over a million empty strings fit under the byte limit. Stop while
// decoding the array, before allocating a PathBuf for every one of them.
fn read_paths<'de, 'a, D: de::Deserializer<'de>>(
    deserializer: D,
) -> Result<Cow<'a, [Entry]>, D::Error> {
    read_entries(deserializer).map(Cow::Owned)
}

fn read_entries<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: de::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Entries<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Entries<T> {
        type Value = Vec<T>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a bounded array of queue entries")
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut paths = Vec::new();
            while let Some(path) = seq.next_element()? {
                if paths.len() == MAX_ENTRIES {
                    return Err(de::Error::custom("too many queue entries"));
                }
                paths.push(path);
            }
            Ok(paths)
        }
    }
    deserializer.deserialize_seq(Entries(std::marker::PhantomData))
}

// As in local_catalog, Unix file identity catches a replacement even when
// size and modification time match. No media scan or content hashing.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Fingerprint {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: SystemTime,
}

fn open_regular(path: &Path) -> io::Result<Option<(File, fs::Metadata)>> {
    if !path.symlink_metadata()?.is_file() {
        return Ok(None);
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    Ok(meta.is_file().then_some((file, meta)))
}

impl ResumeQueue {
    /// Only a local file can be opened paused without resolving a URL.
    pub fn current_path(&self) -> Option<&Path> {
        self.entries.get(self.index)?.local_path()
    }

    fn version(&self) -> u32 {
        if self
            .entries
            .iter()
            .all(|entry| matches!(entry, Entry::Local(_)))
        {
            LOCAL_VERSION
        } else {
            MIXED_VERSION
        }
    }

    /// Never silently drop an unsupported row or change a duplicate's index.
    pub fn capture(list: &Playlist, position: f64) -> Option<Self> {
        if list.len() > MAX_ENTRIES || !matches!(list.current(), Some(PlaylistItem::Local(_))) {
            return None;
        }
        Some(Self {
            index: list.current_index()?,
            position,
            entries: list
                .items()
                .iter()
                .map(Entry::capture)
                .collect::<Option<_>>()?,
            playback: Some(Playback {
                repeat: list.repeat(),
                auto_advance: list.auto_advance(),
                order: list.shuffled_order().unwrap_or_default().to_vec(),
            }),
        })
    }

    /// Restore the visible rows and the actual traversal independently.
    pub fn restore(self, list: &mut Playlist) -> bool {
        if self.current_path().is_none()
            || self
                .playback
                .as_ref()
                .is_some_and(|p| !p.valid(self.entries.len()))
        {
            return false;
        }
        let items: Vec<_> = self.entries.into_iter().map(Entry::into_item).collect();
        let current = items[self.index].clone();
        list.reset(items, &current);
        list.set_current_index(self.index);
        if let Some(playback) = self.playback {
            list.set_repeat(playback.repeat);
            list.set_auto_advance(playback.auto_advance);
            list.restore_shuffle(playback.order);
        }
        true
    }

    // Check the entire list before probing just the current occurrence.
    // Earlier and future entries may live on disconnected volumes.
    fn fingerprint(&self) -> io::Result<Fingerprint> {
        let current = self.current_path().ok_or(ErrorKind::InvalidInput)?;
        if self.entries.len() > MAX_ENTRIES
            || (self.playback.is_none() && self.version() == MIXED_VERSION)
            || self
                .playback
                .as_ref()
                .is_some_and(|p| !p.valid(self.entries.len()))
            || !(0.0..MAX_SECONDS).contains(&self.position)
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut remaining = MAX_BYTES;
        for path in self.entries.iter().filter_map(Entry::local_path) {
            let len = path.as_os_str().len();
            if len > MAX_PATH_BYTES
                || len > remaining
                || path.components().any(|c| c == Component::ParentDir)
                || path
                    .file_name()
                    .is_some_and(|name| name.as_encoded_bytes().starts_with(b"._"))
                || !(PlaylistSource::Local {
                    path: path.to_owned(),
                })
                .valid()
            {
                return Err(ErrorKind::InvalidInput.into());
            }
            remaining -= len;
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let (_, meta) = open_regular(current)?.ok_or(ErrorKind::InvalidInput)?;
        Ok(Fingerprint {
            size: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            created: meta.created()?,
        })
    }
}

fn state_path(config_dir: &Path) -> io::Result<PathBuf> {
    if !config_dir.is_absolute() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(config_dir.join(STATE))
}

/// A startup hint only. The worker still claims and validates the actual
/// handoff. On an I/O error prefer to skip speculative network work.
pub fn may_have_pending_queue(config_dir: &Path) -> bool {
    state_path(config_dir)
        .and_then(|path| path.try_exists())
        .unwrap_or(true)
}

/// Atomically replace a profile's pending queue. A rejected save leaves the
/// previous document intact. Call [`clear`] when there is nothing to resume.
pub fn save(config_dir: &Path, queue: &ResumeQueue) -> io::Result<()> {
    prepare(config_dir, queue)?.commit()
}

/// Only the owner may publish a completed save. A slow media probe that
/// finishes after shutdown's deadline can only drop its temporary file.
pub struct PreparedSave {
    staged: tempfile::NamedTempFile,
    path: PathBuf,
}

impl PreparedSave {
    pub fn commit(self) -> io::Result<()> {
        self.staged.persist(self.path).map_err(|e| e.error)?;
        Ok(())
    }
}

pub fn prepare(config_dir: &Path, queue: &ResumeQueue) -> io::Result<PreparedSave> {
    let path = state_path(config_dir)?;
    let bytes = serde_json::to_vec(&Document {
        version: queue.version(),
        paths: Cow::Borrowed(&queue.entries),
        index: queue.index,
        position: queue.position,
        current: queue.fingerprint()?,
        playback: queue.playback.clone(),
    })?;
    if bytes.len() > MAX_BYTES {
        return Err(ErrorKind::InvalidInput.into());
    }

    let mut directory = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.recursive(true).create(config_dir)?;
    // NamedTempFile creates a private file (0600 on Unix) on the same volume.
    let mut staged = tempfile::NamedTempFile::new_in(config_dir)?;
    staged.write_all(&bytes)?;
    staged.as_file().sync_all()?;
    Ok(PreparedSave { staged, path })
}

/// Consume even a malformed or stale document. Missing, invalid and
/// unavailable queues all yield `Ok(None)`, without selecting a fallback.
pub fn take(config_dir: &Path) -> io::Result<Option<ResumeQueue>> {
    match claim(config_dir)? {
        Some(pending) => pending.read(),
        None => Ok(None),
    }
}

/// Claim a generation in the profile before handing any media I/O to a
/// worker. A late worker must never consume a subsequent quit's document.
pub struct PendingQueue(tempfile::TempPath);

pub fn claim(config_dir: &Path) -> io::Result<Option<PendingQueue>> {
    let path = state_path(config_dir)?;
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(meta) if !meta.is_file() && !meta.is_symlink() => return Ok(None),
        Ok(_) => {}
    }

    // Claim one generation before reading. Concurrent launches cannot both
    // return it, and dropping the claim cannot unlink a newer save.
    let claim = tempfile::NamedTempFile::new_in(config_dir)?.into_temp_path();
    match fs::rename(path, &claim) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(()) => {}
    }
    Ok(Some(PendingQueue(claim)))
}

impl PendingQueue {
    pub fn read(self) -> io::Result<Option<ResumeQueue>> {
        read_claim(self.0)
    }
}

fn read_claim(claim: tempfile::TempPath) -> io::Result<Option<ResumeQueue>> {
    let Some((file, meta)) = open_regular(&claim)? else {
        return Ok(None);
    };
    if meta.len() > MAX_BYTES as u64 {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    claim.close()?;
    if bytes.len() > MAX_BYTES || !bytes.trim_ascii_start().starts_with(b"{") {
        return Ok(None);
    }
    let Ok(doc) = serde_json::from_slice::<Document>(&bytes) else {
        return Ok(None);
    };
    let queue = ResumeQueue {
        entries: doc.paths.into_owned(),
        index: doc.index,
        position: doc.position,
        playback: doc.playback,
    };
    if doc.version != queue.version() || !queue.fingerprint().is_ok_and(|fp| fp == doc.current) {
        return Ok(None);
    }
    Ok(Some(queue))
}

/// Discard the pending queue, if any, without opening it.
pub fn clear(config_dir: &Path) -> io::Result<()> {
    match fs::remove_file(state_path(config_dir)?) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn fixture(root: &Path) -> ResumeQueue {
        let current = root.join("track.flac");
        fs::write(&current, b"original").unwrap();
        ResumeQueue {
            entries: vec![Entry::Local(current)],
            index: 0,
            position: 12.25,
            playback: None,
        }
    }

    fn read_document(config: &Path) -> Value {
        serde_json::from_slice(&fs::read(config.join(STATE)).unwrap()).unwrap()
    }

    #[test]
    fn restores_the_exact_occurrence_and_both_play_next_insertions_once() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("profile");
        let mut paths: Vec<_> = (1..=48)
            .map(|n| root.path().join(format!("Track {n}.flac")))
            .collect();
        paths[26] = paths[3].clone();
        fs::write(&paths[26], b"now playing").unwrap();
        let mut queue = ResumeQueue {
            entries: paths.into_iter().map(Entry::Local).collect(),
            index: 26,
            position: 77.0,
            playback: None,
        };
        save(&config, &queue).unwrap();
        assert_eq!(take(&config).unwrap(), Some(queue.clone()));

        let first = root.path().join("Encore ♫.FLAC");
        let second = root.path().join("Live.mkv");
        queue.entries.splice(
            27..27,
            [Entry::Local(first.clone()), Entry::Local(second.clone())],
        );
        save(&config, &queue).unwrap();
        let restored = take(&config).unwrap().expect("saved queue");
        assert_eq!(restored, queue);
        assert_eq!(restored.entries[restored.index + 1], Entry::Local(first));
        assert_eq!(restored.entries[restored.index + 2], Entry::Local(second));
        assert_eq!(take(&config).unwrap(), None);
    }

    #[test]
    fn relaunch_keeps_shuffle_traversal_and_two_play_next_edits_by_occurrence() {
        use crate::playlist::QueueInsertMode;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("now.wav");
        fs::write(&path, b"media").unwrap();
        let current = PlaylistItem::Local(path.clone());
        let item = |n| PlaylistItem::Local(dir.path().join(format!("song-{n}.wav")));
        let mut items: Vec<_> = (0..12).map(item).collect();
        items[1] = current.clone();
        items[6] = current.clone();
        let mut list = Playlist::from_items(items, None, false);
        list.set_current_index(6);
        list.set_repeat(RepeatMode::All);
        list.set_auto_advance(false);
        list.set_shuffle(true);
        assert!(list.play_next(11));
        list.queue_insert(Some(&path), None, vec![item(42)], QueueInsertMode::PlayNext);
        let queue = ResumeQueue::capture(&list, 77.0).unwrap();
        save(dir.path(), &queue).unwrap();
        let mut restored = Playlist::default();
        assert!(take(dir.path()).unwrap().unwrap().restore(&mut restored));
        assert_eq!(restored.items(), list.items());
        assert_eq!(restored.current_index(), Some(6));
        assert_eq!(restored.repeat(), RepeatMode::All);
        assert!(!restored.auto_advance());
        assert!(restored.shuffle());
        assert_eq!(restored.shuffled_order(), list.shuffled_order());
        assert_eq!(restored.next(), Some(item(42)));
        assert_eq!(restored.next(), Some(item(11)));
        assert_eq!(restored.prev(), Some(item(42)));
        assert_eq!(restored.prev(), Some(current));
        assert_eq!(restored.current_index(), Some(6));

        for order in [json!([0]), json!(vec![0; 13]), json!(vec![13; 13])] {
            save(dir.path(), &queue).unwrap();
            let mut doc = read_document(dir.path());
            doc["playback"]["order"] = order;
            fs::write(dir.path().join(STATE), doc.to_string()).unwrap();
            assert_eq!(take(dir.path()).unwrap(), None);
        }
    }

    fn mixed(root: &Path, page: &str) -> Playlist {
        let current = PlaylistItem::Local(root.join("now.wav"));
        fs::write(root.join("now.wav"), b"media").unwrap();
        let video = PlaylistItem::Url(page.to_owned());
        let mut list = Playlist::from_items(
            vec![current.clone(), video.clone(), current, video],
            None,
            false,
        );
        list.set_current_index(2);
        list
    }

    #[test]
    fn mixed_shuffle_restores_each_play_next_occurrence_by_index() {
        use crate::playlist::QueueInsertMode;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let page = "https://www.youtube.com/watch?v=SameVideo01";
        let mut list = mixed(root, page);
        list.set_repeat(RepeatMode::All);
        list.set_auto_advance(false);
        list.set_shuffle(true);
        let local = PlaylistItem::Local(root.join("next.wav"));
        let video = PlaylistItem::Url("https://www.youtube.com/watch?v=OtherVid_-2".into());
        for item in [&local, &video] {
            assert_eq!(
                list.queue_insert(
                    Some(&root.join("now.wav")),
                    None,
                    vec![item.clone()],
                    QueueInsertMode::PlayNext
                ),
                Some(1)
            );
        }
        let queue = ResumeQueue::capture(&list, 77.25).unwrap();
        save(root, &queue).unwrap();
        let doc = read_document(root);
        assert_eq!(doc["version"], 2);
        assert_eq!(doc["paths"][1], json!({"youtube_id": "SameVideo01"}));
        assert_eq!(doc["paths"][3], json!({"youtube_id": "OtherVid_-2"}));
        let mut restored = Playlist::default();
        let claimed = take(root).unwrap().unwrap();
        assert_eq!(claimed.position, 77.25);
        assert!(claimed.restore(&mut restored));
        assert_eq!(restored.items(), list.items());
        assert_eq!(restored.current_index(), Some(2));
        assert_eq!(restored.repeat(), RepeatMode::All);
        assert!(!restored.auto_advance());
        assert_eq!(restored.shuffled_order(), list.shuffled_order());
        assert_eq!(restored.next(), Some(video));
        assert_eq!(restored.next(), Some(local));
        assert_eq!(take(root).unwrap(), None);
    }

    #[test]
    fn mixed_capture_rejects_an_unsafe_row_or_a_video_cursor_instead_of_substituting() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let good = "https://www.youtube.com/watch?v=SameVideo01";
        let mut list = mixed(root, good);
        assert!(ResumeQueue::capture(&list, 77.0).is_some());
        list.set_current_index(3);
        assert!(ResumeQueue::capture(&list, 77.0).is_none());

        for address in [
            "https://user:pass@www.youtube.com/watch?v=SameVideo01",
            "https://www.youtube.com.evil.test/watch?v=SameVideo01",
            "https://fake.youtube.com/watch?v=SameVideo01",
            "https://www.youtube.com:8844/watch?v=SameVideo01",
            "https://www.youtube.com/watch?v=SameVideo01&v=OtherVid_-2",
            "https://www.youtube.com/watch?v=SameVideo01&%76=OtherVid_-2",
            "https://www.youtube.com/playlist?list=SameVideo01",
            "https://youtu.be/SameVideo01/extra",
            "https://youtu.be/SameVideo01?v=OtherVid_-2",
            "https://www.youtube.com/watch?v=invalid",
            "https://www.youtube.com/watch?v=SameVideo01&signature=secret",
            "https://www.youtube.com/watch?v=SameVideo01&cookie=secret",
            "https://www.youtube.com/watch?v=SameVideo01&unknown=value",
            "https://www.youtube.com/watch?v=SameVideo01&t=token",
            "https://www.youtube.com/watch?v=SameVideo01#t=30,secret",
            "https://www.youtube.com/watch?v=SameVideo01#token=secret",
            "https://r1.googlevideo.com/videoplayback?sig=secret",
            "https://example.org/file.mp4?X-Amz-Signature=secret",
            "https://example.org/video.mp4",
            "okpverified://handoff/file.mp4",
            "okpjellyfin://session/file.mp4",
            "https://example.org/Videos/item/stream?api_key=private",
            "file:///music/song.mp3",
        ] {
            let list = mixed(root, address);
            assert!(ResumeQueue::capture(&list, 77.0).is_none(), "{address}");
        }
    }

    #[test]
    fn mixed_state_rejects_a_forged_id_foreign_metadata_or_a_changed_local_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = root.join(STATE);
        let list = mixed(
            root,
            "https://music.youtube.com/watch?list=PL123&v=SameVideo01",
        );
        save(root, &ResumeQueue::capture(&list, 77.0).unwrap()).unwrap();
        let doc = read_document(root);
        assert!(!doc.to_string().contains("PL123"));
        for row in [
            json!({"youtube_id": "SameVideo01&token=secret"}),
            json!({"youtube_id": "SameVideo01#secret"}),
            json!({"youtube_id": "SameVideo0/"}),
            json!({"youtube_id": "SameVideo0"}),
            json!({"youtube_id": "https://youtu.be/SameVideo01"}),
            json!({"youtube_id": "SameVideo01", "profile": "other"}),
            json!({"youtube_id": "SameVideo01", "headers": {"Cookie": "secret"}}),
            json!({"youtube_id": "SameVideo01", "path": "fallback.wav"}),
            json!({"jellyfin": "other"}),
            json!(["SameVideo01"]),
            json!("https://www.youtube.com/watch?v=SameVideo01"),
            json!("SameVideo01"),
            json!(root.join("..").join("escape.mp4")),
        ] {
            let mut bad = doc.clone();
            bad["paths"][1] = row.clone();
            fs::write(&state, bad.to_string()).unwrap();
            assert_eq!(take(root).unwrap(), None, "{row}");
            assert!(!state.exists());
        }
        for (key, value) in [
            ("version", json!(1)),
            ("index", json!(1)),
            ("index", json!(3)),
            ("playback", Value::Null),
            (
                "playback",
                json!({"repeat": "all", "auto_advance": true, "order": [1,2,2,3]}),
            ),
        ] {
            let mut bad = doc.clone();
            bad[key] = value;
            fs::write(&state, bad.to_string()).unwrap();
            assert_eq!(take(root).unwrap(), None, "{key}");
        }
        fs::write(&state, doc.to_string()).unwrap();
        fs::write(root.join("now.wav"), b"replacement").unwrap();
        assert_eq!(take(root).unwrap(), None);
    }

    #[test]
    fn save_replaces_only_the_pending_queue_and_clear_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("profile");
        assert_eq!(take(&config).unwrap(), None);
        clear(&config).unwrap();
        assert!(!config.exists());

        let mut queue = fixture(root.path());
        fs::create_dir(&config).unwrap();
        let neighbors = ["settings.json", "history.json", "playlists.json"];
        for name in neighbors {
            fs::write(config.join(name), b"independent").unwrap();
        }
        save(&config, &queue).unwrap();
        let path = config.join(STATE);
        let mut first = File::open(&path).unwrap();
        let original = fs::read(&path).unwrap();
        queue.position = 0.0;
        save(&config, &queue).unwrap();
        let mut still_open = Vec::new();
        first.read_to_end(&mut still_open).unwrap();
        assert_eq!(still_open, original);
        let doc = read_document(&config);
        assert_eq!(doc.as_object().unwrap().len(), 5);
        assert_eq!(doc["version"], 1);
        assert_eq!(doc["paths"], json!([root.path().join("track.flac")]));
        assert_eq!(doc["index"], 0);
        assert_eq!(doc["position"], 0.0);
        assert!(doc["current"].is_object());
        assert_eq!(take(&config).unwrap(), Some(queue.clone()));

        save(&config, &queue).unwrap();
        clear(&config).unwrap();
        clear(&config).unwrap();
        assert_eq!(take(&config).unwrap(), None);
        assert_eq!(fs::read_dir(&config).unwrap().count(), neighbors.len());
        for name in neighbors {
            assert_eq!(fs::read(config.join(name)).unwrap(), b"independent");
        }
    }

    #[test]
    fn concurrent_launches_cannot_restore_the_same_save_twice() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let queue = fixture(config);
        save(config, &queue).unwrap();
        let start = std::sync::Barrier::new(8);
        let results = std::thread::scope(|scope| {
            let launches: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        take(config).unwrap()
                    })
                })
                .collect();
            launches
                .into_iter()
                .filter_map(|launch| launch.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(results, [queue]);
    }

    #[test]
    fn one_unsafe_row_rejects_the_whole_queue_on_save_and_take() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let queue = fixture(config);
        save(config, &queue).unwrap();
        let mut doc = read_document(config);
        clear(config).unwrap();
        for bad in [
            PathBuf::from("relative.mp3"),
            PathBuf::from("//server/share/song.mp3"),
            PathBuf::from("file:///music/song.flac"),
            PathBuf::from("https://cdn.example/song.mp3"),
            PathBuf::from("okpjellyfin://session/song.mp3"),
            PathBuf::from("okpverified://handoff/song.mp3"),
            PathBuf::from("edl://song.mp3"),
            PathBuf::from("/dev/fd/song.mp3"),
            config.join("https://cdn.example/song.mp3"),
            config.join("..").join("outside.mp4"),
            config.join("TOKEN=private.mp3"),
            config.join("bad\0name.wav"),
            config.join("line\nbreak.mp4"),
            config.join("nested.m3u8"),
            config.join("playlist.cue"),
            config.join("captions.srt"),
            config.join("._track.flac"),
            config.join("poster.jpg"),
            config.join(format!("{}.mp3", "a".repeat(MAX_PATH_BYTES))),
        ] {
            let mut mixed = queue.clone();
            mixed.entries.push(Entry::Local(bad.clone()));
            assert_eq!(
                save(config, &mixed).unwrap_err().kind(),
                ErrorKind::InvalidInput
            );
            assert!(!config.join(STATE).exists(), "{bad:?}");
            doc["paths"] = json!(mixed.entries);
            fs::write(config.join(STATE), doc.to_string()).unwrap();
            assert_eq!(take(config).unwrap(), None, "{bad:?}");
            assert!(!config.join(STATE).exists());
        }
    }

    #[test]
    fn invalid_input_cannot_replace_a_good_save() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let queue = fixture(config);
        save(config, &queue).unwrap();
        let mut bad = queue.clone();
        for position in [
            -0.01,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            MAX_SECONDS,
        ] {
            bad.position = position;
            assert!(save(config, &bad).is_err());
        }
        bad.position = queue.position;
        bad.index = bad.entries.len();
        assert!(save(config, &bad).is_err());
        bad.index = 0;
        bad.entries.clear();
        assert!(save(config, &bad).is_err());
        assert_eq!(take(config).unwrap(), Some(queue));
    }

    #[test]
    fn corrupt_documents_and_foreign_metadata_are_consumed_without_resuming() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let state = config.join(STATE);
        save(config, &fixture(config)).unwrap();
        let doc = read_document(config);
        for (key, value) in [
            ("version", json!(MIXED_VERSION)),
            ("paths", json!([])),
            ("index", json!(1)),
            ("position", json!(-0.1)),
            ("position", json!(MAX_SECONDS)),
            ("current", Value::Null),
            ("headers", json!({"Authorization": "private"})),
        ] {
            let mut bad = doc.clone();
            bad[key] = value;
            fs::write(&state, bad.to_string()).unwrap();
            assert_eq!(take(config).unwrap(), None, "{key}");
            assert!(!state.exists());
        }
        let array = json!([LOCAL_VERSION, doc["paths"], 0, 1.0, doc["current"]]);
        for bytes in [
            vec![],
            b"{".to_vec(),
            vec![0xff],
            array.to_string().into_bytes(),
        ] {
            fs::write(&state, bytes).unwrap();
            assert_eq!(take(config).unwrap(), None);
            assert!(!state.exists());
        }
    }

    #[test]
    fn document_and_entry_limits_apply_in_both_directions() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let state = config.join(STATE);
        let mut queue = fixture(config);
        save(config, &queue).unwrap();
        let mut doc = read_document(config);
        let mut padded = fs::read(&state).unwrap();
        padded.resize(MAX_BYTES + 1, b' ');
        fs::write(&state, padded).unwrap();
        assert_eq!(take(config).unwrap(), None);
        assert!(!state.exists());

        queue.entries.resize(MAX_ENTRIES, queue.entries[0].clone());
        save(config, &queue).unwrap();
        assert_eq!(take(config).unwrap(), Some(queue.clone()));
        queue.entries.push(queue.entries[0].clone());
        assert!(save(config, &queue).is_err());
        doc["paths"] = json!(queue.entries);
        let oversized = doc.to_string();
        assert!(oversized.len() < MAX_BYTES);
        fs::write(&state, oversized).unwrap();
        assert_eq!(take(config).unwrap(), None);
        assert!(!state.exists());

        queue.entries.truncate(1);
        let long = config.join(format!("{}.flac", "x".repeat(1024)));
        // Raw paths fit, but JSON delimiters alone put the document over budget.
        let count =
            (MAX_BYTES - queue.current_path().unwrap().as_os_str().len()) / long.as_os_str().len();
        queue.entries.resize(count + 1, Entry::Local(long));
        assert!(save(config, &queue).is_err());
        assert!(!state.exists());
    }

    #[test]
    fn a_missing_current_file_never_falls_back_to_another_row_or_reappears() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let mut queue = fixture(config);
        let next = config.join("next.mp3");
        fs::write(&next, b"next").unwrap();
        queue.entries.push(Entry::Local(next));
        save(config, &queue).unwrap();
        let offline = config.join("away.flac");
        fs::rename(queue.current_path().unwrap(), &offline).unwrap();
        assert_eq!(take(config).unwrap(), None);
        assert!(save(config, &queue).is_err());
        fs::rename(&offline, queue.current_path().unwrap()).unwrap();
        assert_eq!(take(config).unwrap(), None);
        fs::remove_file(queue.current_path().unwrap()).unwrap();
        fs::create_dir(queue.current_path().unwrap()).unwrap();
        assert!(save(config, &queue).is_err());
    }

    #[test]
    fn changed_current_file_invalidates_the_saved_position() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let queue = fixture(config);
        save(config, &queue).unwrap();
        fs::write(queue.current_path().unwrap(), b"edited in place").unwrap();
        assert_eq!(take(config).unwrap(), None);
        assert!(!config.join(STATE).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_replacement_with_identical_size_and_mtime_is_still_a_different_file() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let queue = fixture(config);
        let current = queue.current_path().unwrap();
        let mtime = current.metadata().unwrap().modified().unwrap();
        save(config, &queue).unwrap();
        let replacement = config.join("replacement.flac");
        fs::write(&replacement, b"replaced").unwrap();
        File::open(&replacement)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        assert_eq!(
            replacement.metadata().unwrap().len(),
            current.metadata().unwrap().len()
        );
        assert_eq!(replacement.metadata().unwrap().modified().unwrap(), mtime);
        fs::rename(replacement, current).unwrap();
        assert_eq!(take(config).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn state_is_private_and_no_operation_follows_a_state_symlink() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("profile");
        let state = config.join(STATE);
        let other = root.path().join("other.json");
        let mut queue = fixture(root.path());
        save(&config, &queue).unwrap();
        assert_eq!(
            config.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            state.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::rename(&state, &other).unwrap();
        let original = fs::read(&other).unwrap();

        symlink(&other, &state).unwrap();
        assert_eq!(take(&config).unwrap(), None);
        assert!(!state.is_symlink());
        symlink(&other, &state).unwrap();
        clear(&config).unwrap();
        assert!(!state.is_symlink());
        symlink(&other, &state).unwrap();
        queue.position = 99.0;
        save(&config, &queue).unwrap();
        assert!(!state.is_symlink());
        assert_eq!(take(&config).unwrap(), Some(queue));
        assert_eq!(fs::read(other).unwrap(), original);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_names_and_symlinked_current_files_are_never_substituted() {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let mut queue = fixture(config);
        queue.entries.push(Entry::Local(
            config.join(std::ffi::OsStr::from_bytes(b"\xff.mp3")),
        ));
        assert!(save(config, &queue).is_err());
        let alias = config.join("alias.mp3");
        symlink(queue.current_path().unwrap(), &alias).unwrap();
        queue.entries = vec![Entry::Local(alias)];
        assert!(save(config, &queue).is_err());
        assert_eq!(take(config).unwrap(), None);
    }
}

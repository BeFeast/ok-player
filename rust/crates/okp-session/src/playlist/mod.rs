//! The session playlist: what plays next, and the commands that edit it.
//!
//! The model is okp-core's [`Playlist`] (repeat, shuffle, queue insertion,
//! moves, removal, wrap rules); this module is the orchestration around it,
//! one implementation for every shell (macOS through the session engine, GTK
//! directly):
//!
//! - opening one local file plays it at once, alone in Up Next, while its
//!   folder is listed off the caller's thread; the folder's media fill in, in
//!   natural order, when the listing finishes, unless a newer open has
//!   superseded it (#870);
//! - opening several sources plays them as a list in the given order, folders
//!   expanded; opening an M3U file plays its entries. Until they are read the
//!   old playlist stays: picking an item from it drops the read, and what is
//!   queued meanwhile follows the opened items;
//! - previous and next wrap at both ends, like the transport buttons;
//! - the end of a file advances per the repeat mode and restarts the item on
//!   repeat-one; while a folder or playlist file is being read, it waits for
//!   the read, so that the advance sees the playlist the read produces.
//!
//! The module decides and the caller carries out: a step that plays another
//! item comes back as a [`PlannedOpen`], which the session opens through the
//! same validated path as an `open` command and then reports back with
//! [`SessionPlaylist::opened`].
//!
//! A shell that drives its own engine (the GTK shell) holds a
//! [`SessionPlaylist`] directly and talks to it in [`PlaylistItem`]s, so that
//! local paths that are not UTF-8 survive: it asks for a plan ([`open`],
//! [`step`], [`jump`], [`open_list`], [`followed_open`]), loads the planned item
//! itself, reports how the load went, and polls ([`poll`]) for finished reads
//! and for what an end of file plays.
//!
//! [`open`]: SessionPlaylist::open
//! [`step`]: SessionPlaylist::step
//! [`jump`]: SessionPlaylist::jump
//! [`open_list`]: SessionPlaylist::open_list
//! [`followed_open`]: SessionPlaylist::followed_open
//! [`poll`]: SessionPlaylist::poll

pub(crate) mod scan;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use okp_core::m3u::{self, SaveM3uError, SavedM3u};
use okp_core::media_formats;
use okp_core::playlist::{Playlist, PlaylistItem, QueueInsertMode, RepeatMode as CoreRepeatMode};
use okp_core::queue_resume::JellyfinRef;
use okp_core::url_resolver::youtube_playlist::{FlatEntry, PlaylistPage};
use serde::{Deserialize, Serialize};

use crate::history::disk::DiskQuestions;
use crate::protocol::{Command, DispatchResult, MediaSource, RejectReason};
use scan::{Classified, Filesystem, Finished, HostFilesystem, Inbox, Job, Outcome};

pub use scan::{FOLDER_SCAN_LIMIT, Filesystem as FolderReader, Notify, is_playlist_file};

/// A playlist command, carried as `{"command":{"playlist":{"action":{...}}}}`.
/// Indexes count from 0 in the order of [`PlaylistState::items`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PlaylistAction {
    /// Open an individual title without adding other files from its directory.
    OpenTitle {
        source: MediaSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume_from: Option<f64>,
    },
    /// Open files, folders, M3U playlists or URLs, replacing the playlist. One
    /// local media file plays at once with its folder as the playlist; several
    /// sources play in the given order, folders expanded in natural order. An
    /// M3U file counts only when nothing else is media.
    Open {
        sources: Vec<MediaSource>,
        /// Load these external subtitles onto the first opened media, once loaded.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        subtitles: Vec<String>,
    },
    /// Restore the exact saved order and play the selected occurrence.
    OpenSaved {
        sources: Vec<MediaSource>,
        index: usize,
        /// Optional positional display names for the canonical YouTube pages.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        youtube_titles: Vec<Option<String>>,
    },
    /// The next item in play order, wrapping at the end.
    Next {},
    /// The previous item in play order, wrapping at the start.
    Previous {},
    /// Play the item at `index`.
    Jump {
        index: usize,
    },
    /// Add sources around the current item. Only media files and plain
    /// `http`/`https` URLs are queued; the current item and, when appending,
    /// items already queued are skipped.
    Queue {
        sources: Vec<MediaSource>,
        mode: QueueMode,
    },
    /// Move the item at `index` to play right after the current one.
    PlayNext {
        index: usize,
    },
    /// Move the item at `from` to `to` (a position after its removal).
    Move {
        from: usize,
        to: usize,
    },
    /// Remove the item at `index`; never the last one, and the current item only while it waits for
    /// Play with nothing open.
    Remove {
        index: usize,
    },
    /// Remove every item except the current one.
    ClearQueue {},
    /// The shell says what happened to the Jellyfin library, before anything of its queue is shown
    /// again. Which rows stay is decided here.
    LibraryChanged {
        change: LibraryChange,
    },
    SetRepeat {
        mode: RepeatMode,
    },
    /// Shuffle the play order (the current item stays first). A `seed` makes
    /// the order reproducible; without one the session's own seed is used.
    SetShuffle {
        enabled: bool,
        #[serde(default)]
        seed: Option<u64>,
    },
    /// Enable or disable automatic advancement to the next playlist entry at EOF.
    /// Repeat=One replays the current item regardless of this setting.
    SetAutoAdvance {
        enabled: bool,
    },
    /// Save the current playlist items in identity order to an M3U file.
    SavePlaylist {
        path: String,
    },
}

/// What the viewer has done to the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryChange {
    /// A new content policy is on its way. Play Next and the film that plays go through it.
    Policy,
    /// The private session was switched. What waited before it comes back after it.
    PrivateSession,
    /// The viewer signed out, or somebody else did sign in.
    SignedOut,
}

/// What happens when an item ends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatMode {
    /// Stop after the last item.
    #[default]
    Off,
    /// Play the current item again.
    One,
    /// Go back to the first item after the last.
    All,
}

/// Where queued sources go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueMode {
    /// After the last item.
    Append,
    /// Right after the current item, moving sources already queued there.
    PlayNext,
}

/// The playlist a shell renders: the items in their identity order (natural
/// order for a folder, document order for an M3U, the given order for a
/// selection), the current one, and the play modes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaylistState {
    /// This queue still belongs to the private session that opened it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guest: bool,
    /// Canonical container identity survives track changes and queue edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_url: Option<String>,
    pub items: Vec<PlaylistEntry>,
    pub current_index: Option<usize>,
    /// Transport targets in play order, skipping unavailable entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_index: Option<usize>,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    /// A folder is being listed, or an open's folders and playlist files are
    /// being read; the items change when it finishes.
    pub scanning: bool,
    /// The current item is the YouTube video of the last launch. It waits for Play, which
    /// starts it at this second. The session fills it in: the playlist does not know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_at: Option<u64>,
    /// Play was pressed for that item, which has no address yet: its server does not answer, or its
    /// account is not signed in. It plays by itself as soon as it can, for a minute from the press.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub play_asked: bool,
}

/// One item of the playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaylistEntry {
    pub source: MediaSource,
    /// A short label: the file name, or the URL's last segment.
    pub title: String,
}

impl From<CoreRepeatMode> for RepeatMode {
    fn from(mode: CoreRepeatMode) -> Self {
        match mode {
            CoreRepeatMode::Off => Self::Off,
            CoreRepeatMode::One => Self::One,
            CoreRepeatMode::All => Self::All,
        }
    }
}

impl From<RepeatMode> for CoreRepeatMode {
    fn from(mode: RepeatMode) -> Self {
        match mode {
            RepeatMode::Off => Self::Off,
            RepeatMode::One => Self::One,
            RepeatMode::All => Self::All,
        }
    }
}

/// An item to open, and what the playlist does once it has been opened
/// ([`SessionPlaylist::opened`]).
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedOpen {
    subtitles: Vec<PathBuf>,
    automatic: bool,
    item: PlaylistItem,
    resume_from: Option<f64>,
    effect: Effect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Effect {
    /// A step within the playlist: the cursor moves to this index.
    Cursor(usize),
    /// An explicit forward step, possibly past unavailable rows in shuffle order.
    ForwardStep(usize),
    /// A new local file: it plays while its folder is listed, followed only by
    /// what was `queued` while the open that found it was being read.
    Folder { queued: Vec<PlaylistItem> },
    /// A new list and the exact occurrence to play, even among duplicates,
    /// with per-row labels and the display names its URL entries came with.
    List(Vec<PlaylistItem>, usize, Vec<Option<String>>, scan::Titles),
}

/// What follows a current row that was withdrawn ([`SessionPlaylist::withdraw_matching`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Follows {
    pub open: PlannedOpen,
    /// Whether it plays. Otherwise it waits, paused, where it would begin, which for a file with a
    /// place in History is that place: the viewer does not want one row to follow another by itself,
    /// or everything after the withdrawn row was heard.
    pub plays_on: bool,
}

impl PlannedOpen {
    /// What to open.
    pub fn item(&self) -> &PlaylistItem {
        &self.item
    }

    /// Whether the end of the previous item chose this open rather than the
    /// user (History records it as automatic).
    pub fn is_automatic(&self) -> bool {
        self.automatic
    }

    /// How far in the item begins, when the playlist knows.
    pub fn resume_from(&self) -> Option<f64> {
        self.resume_from
    }

    /// Whether this plays the current item again from the start (Repeat One).
    pub fn replays_current(&self) -> bool {
        self.automatic && self.resume_from == Some(0.0)
    }

    /// The same open, `seconds` in.
    pub(crate) fn starting_at(mut self, seconds: f64) -> Self {
        self.resume_from = Some(seconds);
        self
    }

    /// Whether this replaces Up Next: the user opened something new instead of stepping
    /// through what was queued.
    pub fn opens_new_queue(&self) -> bool {
        !matches!(self.effect, Effect::Cursor(_) | Effect::ForwardStep(_))
    }

    /// External subtitles to load onto the item once it is open.
    pub fn subtitles(&self) -> &[PathBuf] {
        &self.subtitles
    }

    /// The `open` command that plays the item.
    pub(crate) fn command(&self) -> Command {
        Command::Open {
            source: MediaSource::from_item(&self.item),
            resume_from: self.resume_from,
            audio_track: None,
            subtitle_track: None,
        }
    }
}

/// The film of a row that the viewer added with Play Next in the Jellyfin library.
fn added_film(item: &PlaylistItem) -> Option<String> {
    match item {
        PlaylistItem::Url(url) => okp_core::jellyfin::added_film(url),
        PlaylistItem::Local(_) => None,
    }
}

/// A film of the library that the viewer added with Play Next, by the address of its row.
#[derive(Clone, Debug)]
pub(crate) struct Added {
    film: String,
    /// What the next start finds it by. None in a private session.
    pub(crate) saved: Option<JellyfinRef>,
    /// The sound and the subtitles that were chosen on its page.
    pub(crate) tracks: Option<okp_core::jellyfin::RowTracks>,
    /// It has not played yet. Such a row follows whatever is opened, and waits when nothing is.
    waits: bool,
}

impl Added {
    pub(crate) fn waits(&self) -> bool {
        self.waits
    }

    fn at(url: &str) -> Option<Self> {
        let saved =
            okp_core::jellyfin::resume_pin(url).map(|(profile, item, edition)| JellyfinRef {
                profile,
                item,
                edition,
            });
        let of_pin = |it: &JellyfinRef| it.item.simple().to_string();
        Some(Self {
            film: okp_core::jellyfin::added_film(url).or_else(|| saved.as_ref().map(of_pin))?,
            saved,
            tracks: okp_core::jellyfin::row_tracks(url),
            waits: true,
        })
    }
}

pub(crate) type AddedRows = HashMap<String, Added>;

/// Whether the library can still say what the row is, now or once its account is back.
fn row_lives(item: &PlaylistItem) -> bool {
    let PlaylistItem::Url(url) = item else {
        return true;
    };
    okp_core::jellyfin::added_row_lives(url) || okp_core::jellyfin::is_resume_placeholder(url)
}

/// Whether the content policy or the server has refused the film. It keeps its row, and may be allowed
/// again. One that waits for its account or for a server that is away is not refused.
pub(crate) fn is_refused(item: &PlaylistItem) -> bool {
    matches!(item, PlaylistItem::Url(url) if okp_core::jellyfin::is_unavailable_playlist_stream(url)
        && !okp_core::jellyfin::is_resume_placeholder(url)
        && okp_core::jellyfin::server_unavailable(url).is_none())
}

/// How the session answers a playlist command.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    Reply(DispatchResult),
    Open(PlannedOpen),
    SavedM3u { count: usize },
}

/// Work that falls due on the session's event thread, or a shell's poll.
#[derive(Debug, Clone, PartialEq)]
pub enum Background {
    Open(PlannedOpen),
    /// An open's folders and playlist files held nothing playable. The
    /// subtitles picked with it were not loaded.
    NothingPlayable {
        subtitles: Vec<PathBuf>,
    },
    /// The current item ended and nothing follows it: auto-advance is off, or
    /// the last item ended with repeat off.
    NothingNext,
}

/// What [`SessionPlaylist::open`] decided.
#[derive(Debug, Clone, PartialEq)]
pub enum Opening {
    /// Open this now.
    Play(PlannedOpen),
    /// The sources' folders or playlist file are being read; [`SessionPlaylist::poll`]
    /// hands back what they play. Until then the current playlist stays.
    Reading,
    /// Nothing among the sources can play.
    Nothing,
}

/// How a planned open went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenOutcome {
    /// The item is open: the playlist moves to it.
    Opened,
    /// The open was accepted but the engine could not load the item; the
    /// playlist still moves to it (the failure is shown for that item), but its
    /// folder is not listed.
    Failed,
    /// The item was not opened; the playlist stays where it was.
    Refused,
}

/// What a queue request did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueOutcome {
    /// This many new entries are in Up Next.
    Queued(usize),
    /// None of the requested entries may join the queue
    /// ([`PlaylistItem::is_queueable`]).
    NothingQueueable,
    /// No media is open, so there is no queue to insert into.
    NothingLoaded,
    /// Every requested entry is already playing or already queued.
    AlreadyQueued,
}

/// Why an M3U file could not be opened ([`read_m3u`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum M3uReadError {
    /// The file is not named as an M3U playlist.
    NotPlaylist,
    /// The file could not be read.
    ReadFailed,
    /// The file names nothing playable.
    Empty,
}

/// The playable entries of the M3U file at `path`, in document order, relative
/// entries resolved against its folder. This reads the file on the caller's
/// thread; [`SessionPlaylist::open`] reads it off the thread instead.
pub fn read_m3u(path: &Path) -> Result<Vec<PlaylistItem>, M3uReadError> {
    read_titled_m3u(path).map(|playlist| playlist.items)
}

/// A playlist file's entries and the names it gives its URL entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedPlaylist {
    pub items: Vec<PlaylistItem>,
    /// Display labels only, keyed by URL; never an address or stream locator.
    pub titles: HashMap<String, String>,
}

/// [`read_m3u`] that also keeps each URL entry's `#EXTINF` name, so a saved
/// copy opened again shows the names it was saved with
/// ([`SessionPlaylist::open_saved`]).
pub fn read_titled_m3u(path: &Path) -> Result<SavedPlaylist, M3uReadError> {
    if !scan::is_playlist_file(path) {
        return Err(M3uReadError::NotPlaylist);
    }
    let text = HostFilesystem
        .read_to_string(path)
        .map_err(|_| M3uReadError::ReadFailed)?;
    let (items, titles) = scan::m3u_titled_items(&text, path);
    if items.is_empty() {
        Err(M3uReadError::Empty)
    } else {
        Ok(SavedPlaylist { items, titles })
    }
}

/// The job in flight: a folder listing or an open's resolution.
struct ActiveJob {
    id: u64,
    cancel: Arc<AtomicBool>,
    subtitles: Vec<PathBuf>,
    kind: JobKind,
    /// Files that have left since it began.
    gone: Vec<PlaylistItem>,
    /// Since when the disk is asked for a remembered file, until the viewer was told of the wait.
    check: Option<Check>,
}

#[derive(Clone, Copy)]
struct Check {
    since: Instant,
    told: bool,
}

enum JobKind {
    /// The folder of `file`, the current local file, is being listed; the
    /// current playlist stays and fills in around it. A newer open of a file
    /// in the same folder retargets the listing instead of starting another.
    Folder { file: PathBuf },
    /// An open of `sources` is being read; the playlist it replaces stays
    /// until then. `queued` is what was queued meanwhile, which follows the
    /// opened items. The same sources opened again reuse the read.
    Resolve {
        sources: Vec<PlaylistItem>,
        queued: Vec<PlaylistItem>,
    },
}

/// The session's playlist, its folder jobs and its change tracking.
pub struct SessionPlaylist {
    list: Playlist,
    /// Display labels only. The URL remains the identity for playback and history.
    url_titles: HashMap<String, String>,
    original_url: Option<String>,
    /// The rows of Play Next that the library has given out.
    added: AddedRows,
    /// Those of them between two queues, see [`Self::play_next_films`].
    waiting: Vec<PlaylistItem>,
    /// The file that was opened with its folder, until that has been read. What the viewer has taken
    /// out of the queue afterwards is not owed any more.
    folder_owed: Option<PlaylistItem>,
    guest: bool,
    /// It was played in a private session. A queue that lost a row of the history is only `guest`.
    private: bool,
    /// The session that started this queue, independent of later edits and switches.
    opened_private: bool,
    /// The private session was switched while an open was being read.
    guest_open: bool,
    /// The opening request and how many more candidates it can try if the
    /// first track turns out to be unavailable. Any queue edit ends this.
    initial_candidates: Option<(u64, usize)>,
    active: Option<ActiveJob>,
    /// The listing of the current file's folder, while a remembered file is looked for. It goes on:
    /// the file may be gone, and then nothing changes.
    listing: Option<ActiveJob>,
    /// Looks for remembered files, on one thread for each volume.
    checks: DiskQuestions<scan::Check, ()>,
    next_job: u64,
    /// The current item reached its end; what plays next is decided as soon
    /// as no folder or playlist file is being read.
    advance_due: bool,
    /// The current item was opened by automatic advance, not by the user.
    automatic_open: bool,
    /// Bumped on every change a shell can see.
    revision: u64,
    published: u64,
    /// The rows that could not play then, with why and with their titles.
    published_refusals: Vec<(usize, &'static str, String)>,
    fs: Arc<dyn Filesystem>,
    inbox: Inbox,
    notify: Notify,
}

impl std::fmt::Debug for SessionPlaylist {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionPlaylist")
            .field("list", &self.list)
            .field("reading", &self.is_reading())
            .field("advance_due", &self.advance_due)
            .finish_non_exhaustive()
    }
}

impl Default for SessionPlaylist {
    /// An empty playlist for a shell that polls instead of being notified.
    fn default() -> Self {
        Self::new(Arc::new(|| {}))
    }
}

impl From<Playlist> for SessionPlaylist {
    /// Carry on from `list`, as it is: its items, cursor, modes and seed.
    fn from(list: Playlist) -> Self {
        Self {
            list,
            ..Self::default()
        }
    }
}

/// Up Next as it was, to be put back ([`SessionPlaylist::put_back`]).
#[derive(Clone, Debug)]
pub(crate) struct KeptQueue {
    list: Playlist,
    original_url: Option<String>,
    url_titles: scan::Titles,
    folder_owed: Option<PlaylistItem>,
    added: AddedRows,
}

impl KeptQueue {
    fn empty() -> Self {
        Self {
            list: Playlist::default(),
            original_url: None,
            url_titles: HashMap::new(),
            folder_owed: None,
            added: AddedRows::new(),
        }
    }

    fn waits(&self, row: &PlaylistItem) -> bool {
        row.url()
            .and_then(|url| self.added.get(url))
            .is_some_and(Added::waits)
    }

    /// Its films of Play Next that have not played, in their order.
    pub(crate) fn films(&self) -> Vec<(PlaylistItem, Added)> {
        let ahead = self.list.current().into_iter().chain(self.list.upcoming());
        let ahead: Vec<_> = ahead.collect();
        let passed = self.list.items().iter().filter(|row| !ahead.contains(row));
        let rows = ahead.iter().copied().chain(passed);
        let films = rows.filter(|row| self.waits(row));
        let marked =
            films.filter_map(|row| Some((row.clone(), self.added.get(row.url()?)?.clone())));
        marked.collect()
    }

    /// The films with these names are added again elsewhere, or have been. False when nothing is left.
    pub(crate) fn forget_films(&mut self, named: &HashSet<String>) -> bool {
        let goes: Vec<_> = self
            .films()
            .into_iter()
            .filter(|(_, mark)| named.contains(&mark.film))
            .map(|(row, _)| row)
            .collect();
        remove_rows(&mut self.list, |row| goes.contains(row));
        !self.list.is_empty()
    }

    /// Play Next for these films, as if the queue had been here when they were added.
    pub(crate) fn add_first(&mut self, films: Vec<(PlaylistItem, Added)>) {
        let Some((first, _)) = films.first().cloned() else {
            return;
        };
        let named: HashSet<_> = films.iter().map(|(_, mark)| mark.film.clone()).collect();
        let again: Vec<_> = self
            .films()
            .into_iter()
            .filter(|(_, mark)| named.contains(&mark.film))
            .collect();
        remove_rows(&mut self.list, |row| again.iter().any(|(it, _)| it == row));
        let rows: Vec<_> = films.iter().map(|(row, _)| row.clone()).collect();
        for (row, mark) in films {
            if let Some(url) = row.url() {
                self.added.insert(url.to_owned(), mark);
            }
        }
        let front = self.list.current().cloned();
        if let Some(front) = front.filter(|row| !self.waits(row)) {
            let (file, url) = match &front {
                PlaylistItem::Local(path) => (Some(path.as_path()), None),
                PlaylistItem::Url(url) => (None, Some(url.as_str())),
            };
            let mode = okp_core::playlist::QueueInsertMode::PlayNext;
            self.list.queue_insert(file, url, rows, mode);
            return;
        }
        let ahead: Vec<_> = self
            .list
            .current()
            .into_iter()
            .chain(self.list.upcoming())
            .collect();
        let behind = self.list.items().iter().filter(|row| !ahead.contains(row));
        let all = behind
            .chain(&rows)
            .chain(ahead.iter().copied())
            .cloned()
            .collect();
        let shuffled = self.list.shuffle();
        self.list.reset(all, &first);
        if shuffled {
            self.list.restore_shuffle((0..self.list.len()).collect());
        }
    }

    pub(crate) fn list(&self) -> &Playlist {
        &self.list
    }

    pub(crate) fn file_left(&mut self, gone: &PlaylistItem) {
        self.list.remove_unavailable_source(gone);
    }

    pub(crate) fn added(&self) -> &AddedRows {
        &self.added
    }

    /// The addresses of the Jellyfin rows end with the client that gave them. The rows wait
    /// for the account again, as after a launch.
    pub(crate) fn wait_for_account(&mut self) {
        for row in self.list.items().to_vec() {
            wait_for_account(&mut self.list, &mut self.added, &row);
        }
    }

    /// The account has left, and its films with it.
    pub(crate) fn account_left(&mut self) {
        self.added.clear();
        remove_rows(&mut self.list, is_of_library);
    }
}

/// Put a row that needs its account in the place of `row`, which is one of the library.
fn wait_for_account(list: &mut Playlist, added: &mut AddedRows, row: &PlaylistItem) {
    let PlaylistItem::Url(url) = row else {
        return;
    };
    if okp_core::jellyfin::is_resume_placeholder(url) {
        return;
    }
    let mark = added.remove(url);
    let known = mark.as_ref().and_then(|it| it.saved.clone());
    if let Some(film) = known.or_else(|| Added::at(url)?.saved) {
        let address = film.unavailable_row();
        list.replace_item(row, PlaylistItem::Url(address.clone()));
        if let Some(mark) = mark {
            added.insert(address, mark);
        }
    }
}

/// Take out these rows of a queue that does not play, the current one too.
fn remove_rows(list: &mut Playlist, goes: impl Fn(&PlaylistItem) -> bool) -> bool {
    let before = list.len();
    while list.current().is_some_and(&goes) {
        list.remove_current();
    }
    list.remove_unavailable_matching(goes);
    list.len() != before
}

pub(crate) fn is_of_library(item: &PlaylistItem) -> bool {
    matches!(item, PlaylistItem::Url(url) if okp_core::jellyfin::is_direct_play(url))
}

impl SessionPlaylist {
    /// Up Next as it is now.
    pub(crate) fn keep_queue(&self) -> KeptQueue {
        KeptQueue {
            list: self.list.clone(),
            original_url: self.original_url.clone(),
            url_titles: self.url_titles.clone(),
            folder_owed: self.folder_owed.clone(),
            added: self.added.clone(),
        }
    }

    /// A private session begins while `open` plays. The films of Play Next behind it leave Up Next, as a
    /// queue of their own that waits for the end of that session, with the address that the first one had
    /// until now. None when there are no such films.
    pub(crate) fn set_films_aside(
        &mut self,
        open: Option<&PlaylistItem>,
    ) -> Option<(PlaylistItem, KeptQueue)> {
        let films = self.films_to_keep().into_iter();
        let films: Vec<_> = films.map(|(row, _)| row).collect();
        self.waiting.retain(|row| !films.contains(row));
        let first = films.first()?.clone();
        let mut list = Playlist::default();
        list.reset(films, &first);
        if self.list.shuffle() {
            list.restore_shuffle((0..list.len()).collect());
        }
        let here = |url: &String| {
            list.items()
                .iter()
                .any(|row| row.url() == Some(url.as_str()))
        };
        let marks = self.added.iter().filter(|(url, _)| here(url));
        let added = marks
            .map(|(url, mark)| (url.clone(), mark.clone()))
            .collect();
        let mut kept = KeptQueue {
            list,
            original_url: None,
            url_titles: HashMap::new(),
            folder_owed: None,
            added,
        };
        let rows = kept.list.items().to_vec();
        kept.wait_for_account(); // while their addresses still say which films they are
        let goes = |row: &PlaylistItem| rows.contains(row) && Some(row) != open;
        self.list.remove_unavailable_matching(goes);
        self.touch();
        Some((first, kept))
    }

    /// Show `queue` again. With `restore_modes`, keep the saved play modes and shuffle order.
    /// `private`: only to look at, and nothing of it goes into what the private session opens.
    pub(crate) fn put_back(&mut self, mut queue: KeptQueue, private: bool, restore_modes: bool) {
        self.stop_reading();
        if !private {
            queue.add_first(self.films_to_keep());
            self.waiting.clear();
        }
        if private {
            // What this session has added goes on waiting for what it opens next. A film from before
            // it can still have its address here, and must not go along.
            let mut films = self.play_next_films();
            films.retain(|row| {
                let mark = row.url().and_then(|url| self.added.get(url));
                mark.is_some_and(|mark| mark.saved.is_none())
            });
            self.waiting = films;
        }
        let modes = (
            self.list.repeat(),
            self.list.shuffle(),
            self.list.auto_advance(),
        );
        self.list = queue.list;
        self.original_url = queue.original_url;
        self.url_titles = queue.url_titles;
        self.folder_owed = queue.folder_owed;
        if private {
            let waiting: HashSet<_> = self.waiting.iter().filter_map(PlaylistItem::url).collect();
            self.added.retain(|url, _| {
                let stays = waiting.contains(url.as_str());
                if !stays {
                    okp_core::jellyfin::release_added_row(url);
                }
                stays
            });
        } else {
            self.added = queue.added;
        }
        if !restore_modes {
            self.list.set_repeat(modes.0);
            if self.list.shuffle() != modes.1 {
                self.list.set_shuffle(modes.1);
            }
            self.list.set_auto_advance(modes.2);
        }
        self.touch();
    }

    /// An empty playlist whose jobs call `notify` when they finish.
    pub fn new(notify: Notify) -> Self {
        Self::with_reader(notify, Arc::new(HostFilesystem))
    }

    /// An empty playlist that reads folders and playlist files through
    /// `reader`; tests pass a slow or huge one.
    pub fn with_reader(notify: Notify, reader: Arc<dyn FolderReader>) -> Self {
        let inbox = scan::Inbox::default();
        let (to, tell) = (Arc::clone(&inbox), Arc::clone(&notify));
        let checks = DiskQuestions::new(move |check: &scan::Check| scan::check(check, &to, &tell));
        let mut list = Playlist::default();
        list.reseed(clock_seed());
        Self {
            list,
            url_titles: HashMap::new(),
            original_url: None,
            added: AddedRows::new(),
            waiting: Vec::new(),
            folder_owed: None,
            guest: false,
            private: false,
            opened_private: false,
            guest_open: false,
            initial_candidates: None,
            active: None,
            listing: None,
            checks,
            next_job: 0,
            advance_due: false,
            automatic_open: false,
            revision: 0,
            published: 0,
            published_refusals: Vec::new(),
            fs: reader,
            inbox,
            notify,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_filesystem(&mut self, fs: Arc<dyn Filesystem>) {
        self.fs = fs;
    }

    /// The playlist: its items, the current one and the play modes. Edits go
    /// through the methods here, so that reads in flight and change tracking
    /// follow them.
    pub fn list(&self) -> &Playlist {
        &self.list
    }

    /// Save the current playlist in its displayed order to the chosen local destination.
    /// A native picker can pass a path without converting its filename to UTF-8.
    /// URL entries keep the names Up Next shows for them, so the copy opens
    /// again with the same labels.
    pub fn save_m3u(&self, destination: PathBuf) -> Result<SavedM3u, SaveM3uError> {
        m3u::save_titled_items(destination, self.list.items(), |item| {
            self.entry_title(item)
        })
    }

    /// Whether a folder or an open's sources are being read.
    pub fn is_reading(&self) -> bool {
        self.active.is_some()
    }

    /// Whether an open's sources are being read (the playlist they replace is
    /// still shown).
    pub fn is_opening(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| matches!(active.kind, JobKind::Resolve { .. }))
    }

    pub(crate) fn is_guest(&self) -> bool {
        self.guest
    }

    pub(crate) fn set_guest(&mut self, guest: bool) {
        if self.guest != guest {
            self.guest = guest;
            // A privacy change does not invalidate pending retry candidates.
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Keep this queue out of the next start until something new is opened: it
    /// was played in a private session, or a source in it was forgotten. For a
    /// shell that opens the media itself.
    pub fn keep_from_next_start(&mut self) {
        self.set_guest(true);
    }

    /// This queue was played in a private session. It stays private after it, until something
    /// new is opened. For a shell that opens the media itself.
    pub fn keep_private(&mut self) {
        self.private = true;
        self.set_guest(true);
    }

    /// Whether what follows in this queue stays private too, as in the shared session.
    #[must_use]
    pub fn is_private(&self) -> bool {
        self.private
    }

    /// Whether the next start may bring this queue back.
    #[must_use]
    pub fn is_kept_from_next_start(&self) -> bool {
        self.guest
    }

    /// The queue the next start may bring back, for
    /// [`FrontQueue`](crate::queue_handoff::FrontQueue): none while it is kept
    /// away, or while an open that replaces it is being read. A remembered file that is still
    /// looked for replaces nothing yet: its disk may stay silent.
    #[must_use]
    pub fn for_next_start(&self) -> Option<&Playlist> {
        (!self.guest && (!self.is_opening() || self.is_checking())).then_some(&self.list)
    }

    fn is_checking(&self) -> bool {
        let active = self.active.as_ref();
        active.is_some_and(|active| active.check.is_some())
    }

    /// A shell that opens the media itself switched the private session. What
    /// is queued by then stays private, and so does an open still being read.
    pub fn private_session_changed(&mut self, private: bool) {
        if private {
            self.keep_private();
        }
        self.guest_open |= self.is_opening();
    }

    /// [`Self::private_session_changed`] for a queue that is set aside under another one. The
    /// session shows none of it, so it is as ordinary as it was once it is back. The shell calls
    /// [`Self::keep_private`] when the session brings it in front or adds to it. The next start
    /// does not bring it back.
    pub fn private_session_changed_aside(&mut self, private: bool) {
        if private {
            self.keep_from_next_start();
        }
        self.guest_open |= self.is_opening();
    }

    /// Whether the private session was switched while the open that is about to
    /// load was being read. The shell asks before it loads: the load can park
    /// this playlist, and the new queue then starts in another one.
    ///
    /// A read that lands is over by then. While one is still running the mark is its own, not
    /// that of a list opened over it.
    pub fn take_open_across_private(&mut self) -> bool {
        !self.is_opening() && std::mem::take(&mut self.guest_open)
    }

    /// A shell that opens the media itself replaced the queue with a new one.
    pub fn new_queue_opened(&mut self, private: bool) {
        let across = self.take_open_across_private();
        self.private = private || across;
        self.opened_private = self.private;
        self.set_guest(self.private);
    }

    /// The queue was opened in a private session, rather than just being shown in one.
    pub fn opened_private(&self) -> bool {
        self.opened_private
    }

    /// Put back Up Next for a local title without changing the playing source.
    pub fn restore_public_local(&mut self, list: Playlist) {
        self.stop_reading();
        self.waiting.clear();
        self.list = list;
        self.folder_owed = None;
        self.guest_open = false;
        self.new_queue_opened(false);
        self.touch();
    }

    /// A public retry can reuse a guest's folder read, but cannot inherit
    /// its Play Next rows. Leave the visible guest queue intact until success.
    pub(crate) fn discard_pending_additions(&mut self) {
        if let Some(ActiveJob {
            kind: JobKind::Resolve { queued, .. },
            ..
        }) = &mut self.active
        {
            queued.clear();
        }
    }

    pub fn state(&self) -> PlaylistState {
        PlaylistState {
            guest: self.guest && !self.list.is_empty(),
            original_url: self.original_url.clone(),
            items: self
                .list
                .items()
                .iter()
                .enumerate()
                .map(|(index, item)| PlaylistEntry {
                    source: MediaSource::from_item(item),
                    title: self
                        .row_title(Some(index), item)
                        .unwrap_or_else(|| item.display_name()),
                })
                .collect(),
            current_index: self.list.current_index(),
            next_index: self.step_index(1),
            previous_index: self.step_index(-1),
            repeat: self.list.repeat().into(),
            shuffle: self.list.shuffle(),
            scanning: self.active.is_some(),
            waiting_at: None,
            play_asked: false,
        }
    }

    fn next_available_index(&self) -> Option<usize> {
        self.list
            .auto_advance_matching(|item| unavailable_reason(item).is_none())
    }

    /// Whether `playing` is what follows itself when it ends now: Repeat One, or Repeat All when
    /// nothing else can play.
    pub fn repeats_current(&self, playing: &PlaylistItem) -> bool {
        self.active.is_none()
            && self.list.current() == Some(playing)
            && self.next_available_index().is_some()
            && self.next_available_index() == self.list.current_index()
    }

    pub fn queue_view(&self, media_title: Option<&str>) -> crate::queue::QueueView {
        let mut view = crate::queue::QueueView::project(
            self.list.items(),
            self.list.current_index(),
            self.next_available_index(),
            media_title,
            self.active.is_some(),
        )
        .with_modes(
            self.list.repeat().into(),
            self.list.shuffle(),
            self.list.auto_advance(),
        );
        if self.list.labels().is_empty()
            && self.url_titles.is_empty()
            && !self.list.items().iter().any(|item| {
                matches!(item, PlaylistItem::Url(url) if okp_core::jellyfin::is_direct_play(url))
            })
        {
            return view;
        }
        for row in &mut view.rows {
            let Some(item) = self.list.get(row.index) else {
                continue;
            };
            if let Some(reason) = unavailable_reason(item) {
                row.unavailable_reason = Some(reason.to_owned());
                row.title = title_or(reason, item);
                // Show the row even for a single item, so Retry stays reachable.
                view.heading.get_or_insert_with(|| "QUEUE · 1".to_owned());
            } else if (Some(row.index) != view.current_index
                || media_title.is_none_or(str::is_empty))
                && let Some(title) = self.row_title(Some(row.index), item)
            {
                row.title = title;
            }
        }
        view
    }

    /// Whether a row of the current queue is named by something else than its file or
    /// address: a title from a playlist lookup or of a server, or why it cannot open. The rows of
    /// the last start have only the title of the server, once the account is there (#1812).
    #[must_use]
    pub fn has_entry_titles(&self) -> bool {
        !self.url_titles.is_empty()
            || self.list.items().iter().any(|item| {
                unavailable_reason(item).is_some()
                    || matches!(item, PlaylistItem::Url(url)
                        if okp_core::jellyfin::direct_play_title(url).is_some())
            })
    }

    pub fn set_url_title(&mut self, url: String, title: String) {
        let title = title.trim();
        if !title.is_empty() {
            self.url_titles.insert(url, title.to_owned());
        }
    }

    pub(crate) fn planned_title(&self, open: &PlannedOpen) -> Option<String> {
        match &open.effect {
            Effect::Cursor(index) | Effect::ForwardStep(index) => {
                self.row_title(Some(*index), open.item())
            }
            Effect::List(items, index, labels, titles) => labels
                .get(*index)
                .and_then(Clone::clone)
                .or_else(|| match items.get(*index) {
                    Some(PlaylistItem::Url(url)) => titles.get(url).cloned(),
                    _ => None,
                }),
            Effect::Folder { .. } => None,
        }
    }

    pub fn entry_title(&self, item: &PlaylistItem) -> Option<String> {
        let index = self
            .list
            .current_index()
            .filter(|&i| self.list.get(i) == Some(item));
        self.row_title(index, item)
    }

    fn row_title(&self, index: Option<usize>, item: &PlaylistItem) -> Option<String> {
        if let Some(reason) = unavailable_reason(item) {
            return Some(title_or(reason, item));
        }
        match item {
            PlaylistItem::Url(url) => index
                .and_then(|i| self.list.labels().get(i))
                .and_then(Clone::clone)
                .or_else(|| self.url_titles.get(url).cloned())
                .or_else(|| okp_core::jellyfin::direct_play_title(url)),
            PlaylistItem::Local(_) => None,
        }
    }

    fn prune_titles(&mut self) {
        if self.url_titles.is_empty() {
            return;
        }
        let remaining: HashSet<_> = self
            .list
            .items()
            .iter()
            .filter_map(|item| match item {
                PlaylistItem::Url(url) => Some(url.as_str()),
                PlaylistItem::Local(_) => None,
            })
            .collect();
        self.url_titles
            .retain(|url, _| remaining.contains(url.as_str()));
    }

    pub fn expand_playlist(
        &mut self,
        entries: Vec<FlatEntry>,
        request_id: u64,
    ) -> Option<PlaylistItem> {
        // Flat metadata can be stale. Never turn an unavailable first video
        // into an unbounded series of full stream lookups.
        const MAX_INITIAL_ATTEMPTS: usize = 3;
        let attempts = entries.len().min(MAX_INITIAL_ATTEMPTS);
        let items = entries
            .iter()
            .map(|entry| PlaylistItem::Url(entry.url.clone()))
            .collect();
        if !self.list.expand_current(items) {
            return None;
        }
        self.url_titles.extend(
            entries
                .into_iter()
                .filter_map(|entry| Some((entry.url, entry.title?))),
        );
        self.touch();
        self.initial_candidates = Some((request_id, attempts - 1));
        self.list.current().cloned()
    }

    pub fn skip_unavailable_start(&mut self, request_id: u64) -> Option<PlaylistItem> {
        let (opening, remaining) = self.initial_candidates.take()?;
        if opening != request_id || remaining == 0 {
            return None;
        }
        let index = self.list.current_index()?;
        if !self.list.set_current_index(index + 1) || !self.remove(index) {
            return None;
        }
        self.initial_candidates = Some((request_id, remaining - 1));
        self.list.current().cloned()
    }

    /// Apply persisted playback defaults when a session starts.
    pub fn apply_defaults(&mut self, repeat: CoreRepeatMode, shuffle: bool, auto_advance: bool) {
        self.list.set_repeat(repeat);
        self.list.set_shuffle(shuffle);
        self.list.set_auto_advance(auto_advance);
    }

    /// Apply live playback settings changes and mark the playlist dirty if any mode changed.
    pub fn apply_playback_settings(
        &mut self,
        repeat: Option<CoreRepeatMode>,
        shuffle: Option<bool>,
        auto_advance: Option<bool>,
    ) -> bool {
        let mut changed = false;
        if let Some(repeat) = repeat
            && self.list.repeat() != repeat
        {
            self.list.set_repeat(repeat);
            changed = true;
        }
        if let Some(shuffle) = shuffle
            && self.list.shuffle() != shuffle
        {
            self.list.set_shuffle(shuffle);
            changed = true;
        }
        if let Some(auto_advance) = auto_advance
            && self.list.auto_advance() != auto_advance
        {
            self.list.set_auto_advance(auto_advance);
            changed = true;
        }
        if changed {
            self.touch();
        }
        changed
    }

    pub(crate) fn command_context(&self) -> crate::commands::PlaylistContext {
        crate::commands::PlaylistContext {
            count: self.list.items().len(),
            repeat: self.list.repeat(),
            shuffle: self.list.shuffle(),
            auto_advance: self.list.auto_advance(),
        }
    }

    /// Remove a source that became unavailable (such as a file moved to Trash).
    /// Returns whether the playlist changed.
    pub fn remove_unavailable_source(&mut self, source: &PlaylistItem) -> bool {
        self.remove_unavailable_matching(|item| item == source)
    }

    /// The local file `gone` has left the disk. What is being read may have seen it before, so it
    /// is left out of that too.
    pub fn file_left(&mut self, gone: &PlaylistItem) -> bool {
        self.read_without(gone);
        self.remove_unavailable_source(gone)
    }

    /// Leave the local file `gone` out of what is being read, for a queue whose rows are taken out
    /// in another way.
    pub fn read_without(&mut self, gone: &PlaylistItem) {
        for active in self.active.iter_mut().chain(&mut self.listing) {
            active.gone.push(gone.clone());
        }
    }

    pub fn remove_unavailable_matching(
        &mut self,
        unavailable: impl Fn(&PlaylistItem) -> bool,
    ) -> bool {
        let removed = self.list.remove_unavailable_matching(unavailable) > 0;
        if removed {
            self.prune_titles();
            self.touch();
        }
        removed
    }

    /// The server withdrew the rows that `gone` names. When the current one is among them, the cursor
    /// moves to the next row that can play, and that is what to open. The viewer did not choose it.
    pub fn withdraw_matching(&mut self, gone: impl Fn(&PlaylistItem) -> bool) -> Option<Follows> {
        let before = self.list.items().len();
        let playable = |item: &PlaylistItem| unavailable_reason(item).is_none();
        let next = self.list.withdraw_matching(gone, playable);
        if self.list.items().len() != before {
            self.prune_titles();
            self.touch();
        }
        let next = next?;
        let plays_on = match self.list.repeat() {
            CoreRepeatMode::One => true,
            CoreRepeatMode::All => self.list.auto_advance(),
            CoreRepeatMode::Off => self.list.auto_advance() && !next.wraps,
        };
        Some(Follows {
            open: PlannedOpen {
                subtitles: Vec::new(),
                automatic: true,
                item: self.list.get(next.index)?.clone(),
                resume_from: None,
                effect: Effect::Cursor(next.index),
            },
            plays_on,
        })
    }

    /// A parked queue can lose its selected source when an account disconnects.
    pub fn select_first_remaining(&mut self) -> bool {
        if self.list.current().is_some() || !self.list.set_current_index(0) {
            return false;
        }
        self.touch();
        true
    }

    /// The state, if it changed since the last call.
    pub fn take_changed(&mut self) -> Option<PlaylistState> {
        // The decoder finds out that a film does not open, or opens again, and tells no playlist.
        // Its title can stay the same, so that nothing else says that the row looks different (#1793).
        let refusals = self.refusals();
        if self.revision == self.published && refusals == self.published_refusals {
            return None;
        }
        if self.published != self.revision {
            self.release_added();
        }
        self.published = self.revision;
        self.published_refusals = refusals;
        Some(self.state())
    }

    fn refusals(&self) -> Vec<(usize, &'static str, String)> {
        let rows = self.list.items().iter().enumerate();
        rows.filter_map(|(index, item)| {
            unavailable_reason(item).map(|reason| (index, reason, title_or(reason, item)))
        })
        .collect()
    }

    /// Decide a playlist command. `current` is the media the session has open.
    pub(crate) fn dispatch(
        &mut self,
        action: &PlaylistAction,
        current: Option<&PlaylistItem>,
    ) -> Step {
        match action {
            PlaylistAction::OpenTitle {
                source,
                resume_from,
            } => {
                let item = source.to_item();
                // A playlist file explicitly requests its contents.
                if matches!(&item, PlaylistItem::Local(path) if is_playlist_file(path)) {
                    return self.dispatch(
                        &PlaylistAction::Open {
                            sources: vec![source.clone()],
                            subtitles: Vec::new(),
                        },
                        current,
                    );
                }
                Self::planned(self.open_list(vec![item]).map(|mut open| {
                    open.resume_from = *resume_from;
                    open
                }))
            }
            PlaylistAction::Open { sources, subtitles } => {
                let sources: Vec<PlaylistItem> = sources.iter().map(MediaSource::to_item).collect();
                let subtitles = subtitles.iter().map(PathBuf::from).collect();
                match self.open(&sources, subtitles) {
                    Opening::Play(open) => Step::Open(open),
                    Opening::Reading => Step::Reply(DispatchResult::Applied {}),
                    Opening::Nothing => Step::Reply(DispatchResult::NoOp {}),
                }
            }
            PlaylistAction::OpenSaved {
                sources,
                index,
                youtube_titles,
            } => {
                let items: Vec<_> = sources.iter().map(MediaSource::to_item).collect();
                if *index >= items.len()
                    || !items.iter().all(is_saved_item)
                    || (!youtube_titles.is_empty() && youtube_titles.len() != items.len())
                {
                    return Step::Reply(DispatchResult::Rejected {
                        reason: RejectReason::InvalidArgument,
                        message: "This playlist or track is unavailable.".to_owned(),
                    });
                }
                // Each URL above is either a verified page or a live Jellyfin
                // grant. Only the server may supply titles for the latter.
                let titles = items
                    .iter()
                    .zip(youtube_titles)
                    .map(|(item, label)| match item {
                        PlaylistItem::Url(url) if !okp_core::jellyfin::is_direct_play(url) => label
                            .as_ref()
                            .filter(|s| okp_core::playlist_library::valid_label(s))
                            .cloned(),
                        _ => None,
                    })
                    .collect();
                Step::Open(PlannedOpen {
                    subtitles: Vec::new(),
                    automatic: false,
                    item: items[*index].clone(),
                    resume_from: None,
                    effect: Effect::List(items, *index, titles, scan::Titles::new()),
                })
            }
            PlaylistAction::Next {} => Self::planned(self.step(1)),
            PlaylistAction::Previous {} => Self::planned(self.step(-1)),
            PlaylistAction::Jump { index } => Self::planned(self.choose(*index)),
            PlaylistAction::Queue { sources, mode } => {
                let mode = match mode {
                    QueueMode::Append => QueueInsertMode::Append,
                    QueueMode::PlayNext => QueueInsertMode::PlayNext,
                };
                let items = sources.iter().map(MediaSource::to_item).collect();
                Step::Reply(match self.queue(items, mode, current) {
                    QueueOutcome::Queued(_) => DispatchResult::Applied {},
                    QueueOutcome::NothingQueueable | QueueOutcome::AlreadyQueued => {
                        DispatchResult::NoOp {}
                    }
                    QueueOutcome::NothingLoaded => DispatchResult::Rejected {
                        reason: RejectReason::NoActiveMedia,
                        message: RejectReason::NoActiveMedia.describe().to_owned(),
                    },
                })
            }
            PlaylistAction::PlayNext { index } => Self::edited(self.play_next(*index)),
            PlaylistAction::Move { from, to } => Self::edited(self.reorder(*from, *to)),
            PlaylistAction::Remove { index } => Self::edited(self.remove(*index)),
            PlaylistAction::ClearQueue {} => Self::edited(self.clear_queue()),
            // The session answers it: it knows what plays.
            PlaylistAction::LibraryChanged { .. } => Step::Reply(DispatchResult::NoOp {}),
            PlaylistAction::SetRepeat { mode } => {
                Self::edited(self.set_repeat(CoreRepeatMode::from(*mode)))
            }
            PlaylistAction::SetShuffle { enabled, seed } => match seed {
                Some(seed) => Self::edited(self.reshuffle(*enabled, *seed)),
                None => Self::edited(self.set_shuffle(*enabled)),
            },
            PlaylistAction::SetAutoAdvance { enabled } => {
                Self::edited(self.set_auto_advance(*enabled))
            }
            PlaylistAction::SavePlaylist { path } => {
                let destination = PathBuf::from(path);
                if path.trim().is_empty() || !destination.is_absolute() {
                    return Step::Reply(DispatchResult::Rejected {
                        reason: RejectReason::InvalidArgument,
                        message: "Choose an absolute file path for the playlist.".to_owned(),
                    });
                }
                match self.save_m3u(destination) {
                    Ok(saved) => Step::SavedM3u { count: saved.count },
                    Err(SaveM3uError::Empty) => Step::Reply(DispatchResult::Rejected {
                        reason: RejectReason::NoActiveMedia,
                        message: "No playlist to save".to_owned(),
                    }),
                    Err(SaveM3uError::InvalidPath) => Step::Reply(DispatchResult::Rejected {
                        reason: RejectReason::InvalidArgument,
                        message: "Choose a valid file path for the playlist.".to_owned(),
                    }),
                    Err(SaveM3uError::Io(error)) => Step::Reply(DispatchResult::Rejected {
                        reason: RejectReason::Unavailable,
                        message: format!("Could not save playlist: {error}"),
                    }),
                }
            }
        }
    }

    fn planned(open: Option<PlannedOpen>) -> Step {
        match open {
            Some(open) => Step::Open(open),
            None => Step::Reply(DispatchResult::NoOp {}),
        }
    }

    fn edited(changed: bool) -> Step {
        Step::Reply(if changed {
            DispatchResult::Applied {}
        } else {
            DispatchResult::NoOp {}
        })
    }

    /// Open files, folders, M3U playlists or URLs, replacing the playlist. One
    /// local media file plays at once with its folder as the playlist; several
    /// sources play in the given order, folders expanded in natural order. An
    /// M3U file counts only when nothing else is media. `subtitles` are loaded
    /// onto the first opened media.
    ///
    /// A newer open supersedes an open still being read as soon as it is
    /// asked for, whatever it turns out to play: the read's result never
    /// comes back. A folder listing for the current file is left to
    /// [`Self::opened`], which keeps it for a file of the same folder.
    pub fn open(&mut self, sources: &[PlaylistItem], subtitles: Vec<PathBuf>) -> Opening {
        let classified = scan::classify(sources);
        // Subtitles alone open nothing over a remembered file that is looked for.
        let adds = self.is_checking()
            && matches!(classified, Classified::Resolved(scan::Resolution::Nothing));
        if matches!(classified, Classified::Resolved(_)) && self.is_opening() && !adds {
            self.leave_opening();
            self.advance_due = false;
            self.touch();
        }
        match classified {
            Classified::Resolved(scan::Resolution::Nothing) => Opening::Nothing,
            Classified::Resolved(scan::Resolution::Folder(path)) => Opening::Play(PlannedOpen {
                subtitles,
                automatic: false,
                item: PlaylistItem::Local(path),
                resume_from: None,
                effect: Effect::Folder { queued: Vec::new() },
            }),
            Classified::Resolved(scan::Resolution::List(items)) => Opening::Play(PlannedOpen {
                subtitles,
                automatic: false,
                item: items[0].clone(),
                resume_from: None,
                effect: Effect::List(items, 0, Vec::new(), scan::Titles::new()),
            }),
            Classified::Resolved(scan::Resolution::Saved(items, titles)) => {
                Opening::Play(PlannedOpen {
                    subtitles,
                    automatic: false,
                    item: items[0].clone(),
                    resume_from: None,
                    effect: Effect::List(items, 0, Vec::new(), titles),
                })
            }
            Classified::NeedsFilesystem => {
                // The same sources opened again while they are still being read
                // keep that read: a thread stuck in a read of a hung mount cannot
                // be stopped, so opening the same folder again must not pile up
                // a stuck thread per open.
                if let Some(ActiveJob {
                    kind:
                        JobKind::Resolve {
                            sources: reading,
                            queued,
                        },
                    subtitles: pending,
                    ..
                }) = &mut self.active
                    && reading.as_slice() == sources
                {
                    *pending = subtitles;
                    // It is the viewer's new choice, without what a private session queued behind
                    // the one before.
                    if std::mem::take(&mut self.guest_open) {
                        queued.clear();
                    }
                    return Opening::Reading;
                }
                self.supersede();
                if !self.start(Job::Resolve(sources.to_vec())) {
                    self.touch();
                    return Opening::Nothing;
                }
                if let Some(active) = &mut self.active {
                    active.subtitles = subtitles;
                }
                self.touch();
                Opening::Reading
            }
        }
    }

    /// Open a file that a list of the shell remembers, such as History, once the disk says that it
    /// is there. As with [`Self::open`] of a folder, what plays goes on until then, and whatever
    /// the viewer opens later wins. [`Self::poll`] hands out the open, or
    /// [`Background::NothingPlayable`] when the file is gone.
    ///
    /// Waits for the disk no longer than `patience`, so that one which is awake has answered by the
    /// next [`Self::poll`]. The same file asked for again is looked at once more: its share may be
    /// mounted anew, and that one answers.
    pub fn open_remembered(&mut self, file: PathBuf, patience: Duration) {
        let sources = vec![PlaylistItem::Local(file.clone())];
        if let Some(ActiveJob {
            id,
            kind:
                JobKind::Resolve {
                    sources: asked,
                    queued,
                },
            check: Some(check),
            ..
        }) = &mut self.active
            && *asked == sources
        {
            // The new choice, as in `open`, and the viewer is told again why nothing opens.
            check.told = false;
            let job = *id;
            if std::mem::take(&mut self.guest_open) {
                queued.clear();
            }
            self.ask_disk(job, file, patience);
            return;
        }
        self.leave_opening();
        self.guest_open = false;
        self.listing = self.active.take();
        self.next_job += 1;
        let job = self.next_job;
        self.active = Some(ActiveJob {
            id: job,
            cancel: Arc::default(),
            subtitles: Vec::new(),
            kind: JobKind::Resolve {
                sources,
                queued: Vec::new(),
            },
            gone: Vec::new(),
            check: Some(Check {
                since: Instant::now(),
                told: false,
            }),
        });
        self.touch();
        self.checks.retain(|_| false); // what was asked before is not wanted any more
        self.ask_disk(job, file, patience);
    }

    /// Wake the shell when a single-file disk check has an answer for [`Self::poll`].
    pub fn set_disk_waker(&self, wake: Notify) {
        self.checks.set_waker(wake);
    }

    fn ask_disk(&self, job: u64, file: PathBuf, patience: Duration) {
        let about = scan::Check::Remembered(Arc::clone(&self.fs), job, file.clone());
        self.checks.ask([(job.to_string(), Some(file), about)]);
        self.checks.settle(patience);
    }

    /// Whether a read under way can still add rows to this queue. A remembered file that is looked
    /// for adds none: it opens a queue of its own.
    #[must_use]
    pub fn may_gain_rows(&self) -> bool {
        self.listing.is_some() || self.is_reading() && !self.is_checking()
    }

    /// Whether the disk has not said for `limit` if the remembered file is there. True once for
    /// each time that the viewer asked for it.
    pub fn waits_for_disk(&mut self, limit: Duration) -> bool {
        let check = self
            .active
            .as_mut()
            .and_then(|active| active.check.as_mut());
        check.is_some_and(|check| {
            check.since.elapsed() >= limit && !std::mem::replace(&mut check.told, true)
        })
    }

    /// The remembered file that is looked for, to be opened.
    #[must_use]
    pub fn looks_for(&self) -> Option<&PlaylistItem> {
        match self.active.as_ref()? {
            ActiveJob {
                kind: JobKind::Resolve { sources, .. },
                check: Some(_),
                ..
            } => sources.first(),
            _ => None,
        }
    }

    /// Play `items` in this order, starting with the first: a playlist file a
    /// shell has read, or a launch's list. Unlike [`Self::open`] nothing is
    /// expanded and repeats stay; entries that cannot play are dropped.
    pub fn open_list(&self, items: Vec<PlaylistItem>) -> Option<PlannedOpen> {
        self.open_saved(SavedPlaylist {
            items,
            titles: HashMap::new(),
        })
    }

    /// [`Self::open_list`] for a playlist file read with its names
    /// ([`read_titled_m3u`]): Up Next shows each URL entry by the name it was
    /// saved with until the media's own title is known.
    pub fn open_saved(&self, playlist: SavedPlaylist) -> Option<PlannedOpen> {
        let items: Vec<PlaylistItem> = playlist.items.into_iter().filter(is_playable).collect();
        let titles = playlist
            .titles
            .into_iter()
            .filter_map(|(url, title)| Some((url, m3u::display_title(&title)?)))
            .collect();
        Some(PlannedOpen {
            subtitles: Vec::new(),
            automatic: false,
            item: items.first()?.clone(),
            resume_from: None,
            effect: Effect::List(items, 0, Vec::new(), titles),
        })
    }

    /// Item navigation wraps independently of the automatic advance and repeat settings.
    pub fn step_index(&self, direction: isize) -> Option<usize> {
        self.list.playable_step_index(direction, true)
    }

    pub fn step(&self, direction: isize) -> Option<PlannedOpen> {
        let index = self.step_index(direction)?;
        if direction < 0 {
            return self.choose(index);
        }
        // Next comes to an episode that was not opened yet at its beginning.
        let mut open = self.goes_on(index, okp_core::jellyfin::place_left)?;
        if direction == 1 {
            open.effect = Effect::ForwardStep(index);
        }
        Some(open)
    }

    /// The viewer goes to the item at `index`. A film of the library goes on where it was left
    /// (#1792), also on another day (#1801). One that the queue comes to by itself begins at its
    /// beginning, and so does the current one.
    pub fn choose(&self, index: usize) -> Option<PlannedOpen> {
        self.goes_on(index, okp_core::jellyfin::place_kept)
    }

    fn goes_on(&self, index: usize, place: fn(&str) -> Option<f64>) -> Option<PlannedOpen> {
        let mut open = self.jump(index)?;
        if self.list.current_index() != Some(index)
            && let PlaylistItem::Url(url) = &open.item
        {
            open.resume_from = place(url);
        }
        Some(open)
    }

    /// Play the item at `index`.
    pub fn jump(&self, index: usize) -> Option<PlannedOpen> {
        Some(PlannedOpen {
            subtitles: Vec::new(),
            automatic: false,
            item: self.list.get(index)?.clone(),
            resume_from: None,
            effect: Effect::Cursor(index),
        })
    }

    /// Move the item at `index` to play right after the current one.
    pub fn play_next(&mut self, index: usize) -> bool {
        let changed = self.list.play_next(index);
        self.changed(changed)
    }

    /// Move the item at `from` to `to` (a position after its removal).
    pub fn reorder(&mut self, from: usize, to: usize) -> bool {
        // Films that wait with nothing open stand in the order in which they will play.
        let order = self.list.shuffled_order();
        let as_shown = order.is_some_and(|order| order.iter().copied().eq(0..order.len()));
        let changed = self.list.reorder(from, to);
        if changed {
            self.films_play_as_shown(as_shown);
        }
        self.changed(changed)
    }

    /// With Shuffle a drag moves no turn. The films of Play Next keep the turns they have together, and
    /// take them in the order in which they stand now.
    fn films_play_as_shown(&mut self, all: bool) {
        let Some(mut order) = self.list.shuffled_order().map(<[usize]>::to_vec) else {
            return;
        };
        let waits = |index: &usize| self.list.get(*index).is_some_and(|row| self.waits(row));
        let current = self.list.current_index();
        if all {
            order = (0..self.list.len()).collect();
        } else {
            let at = order.iter().position(|index| Some(*index) == current);
            let behind = at.map_or(0, |at| at + 1);
            let turns: Vec<_> = (behind..order.len())
                .filter(|at| waits(&order[*at]))
                .collect();
            let mut films: Vec<_> = turns.iter().map(|at| order[*at]).collect();
            films.sort_unstable();
            for (at, film) in turns.into_iter().zip(films) {
                order[at] = film;
            }
        }
        self.list.restore_shuffle(order);
    }

    /// The viewer has taken rows out. When the file whose folder is still being read was one of
    /// them, nothing of that folder comes any more.
    fn leave_folder(&mut self) {
        let rows = self.list.items();
        let left = |job: &mut ActiveJob| matches!(&job.kind, JobKind::Folder { file } if !rows.contains(&PlaylistItem::Local(file.clone())));
        let jobs = [self.active.take_if(left), self.listing.take_if(left)];
        for job in jobs.into_iter().flatten() {
            job.cancel.store(true, Ordering::Release);
        }
    }

    /// Remove the item at `index`; never the current item or the last one.
    pub fn remove(&mut self, index: usize) -> bool {
        let changed = self.list.remove(index);
        if changed {
            self.leave_folder();
            self.prune_titles();
        }
        self.changed(changed)
    }

    /// Take out the row in front, which waits for Play.
    pub(crate) fn remove_front(&mut self) -> bool {
        let changed = self.list.remove_current();
        if changed {
            self.leave_folder();
            self.prune_titles();
        }
        if self.list.is_empty() {
            self.closed();
        }
        self.changed(changed)
    }

    /// Remove every item except the current one.
    pub fn clear_queue(&mut self) -> bool {
        let changed = self.list.clear_queue();
        if changed {
            self.leave_folder();
            self.prune_titles();
        }
        self.changed(changed)
    }

    pub fn set_repeat(&mut self, mode: CoreRepeatMode) -> bool {
        let changed = self.list.repeat() != mode;
        self.list.set_repeat(mode);
        self.changed(changed)
    }

    /// Shuffle the play order with the playlist's own seed (the current item
    /// stays first), or restore the identity order.
    pub fn set_shuffle(&mut self, enabled: bool) -> bool {
        let changed = self.list.shuffle() != enabled;
        self.list.set_shuffle(enabled);
        self.changed(changed)
    }

    /// Rebuild the play order from `seed`, even if shuffle was already on.
    pub fn reshuffle(&mut self, enabled: bool, seed: u64) -> bool {
        self.list.reseed(seed);
        self.list.set_shuffle(false);
        self.list.set_shuffle(enabled);
        self.changed(true)
    }

    pub fn set_auto_advance(&mut self, enabled: bool) -> bool {
        let changed = self.list.auto_advance() != enabled;
        self.list.set_auto_advance(enabled);
        self.changed(changed)
    }

    /// Follow a command the session forwarded to the engine: an open replaces
    /// the playlist, a close empties it.
    pub(crate) fn follow(&mut self, command: &Command, result: &DispatchResult) {
        if matches!(result, DispatchResult::Rejected { .. }) {
            return;
        }
        match command {
            Command::Open { source, .. } => {
                if let Some(outcome) = Self::outcome_of(result) {
                    // The session plays a URL without its start time (`?t=`).
                    let item = match source.to_item() {
                        PlaylistItem::Url(url) => {
                            PlaylistItem::Url(okp_core::url_start::url_identity(&url))
                        }
                        item => item,
                    };
                    self.followed_open(item, outcome);
                }
            }
            Command::Close {} => self.closed(),
            _ => {}
        }
    }

    /// Whether the local `file` is all there is, and nothing of its folder is still to come.
    pub(crate) fn is_alone(&self, file: &PlaylistItem) -> bool {
        self.folder_owed.as_ref() != Some(file)
            && matches!(file, PlaylistItem::Local(_))
            && self.list.items() == [file.clone()]
    }

    /// The session opened `file` again, which [`Self::is_alone`]. It stays so.
    pub(crate) fn reopened_alone(&mut self, file: PlaylistItem, result: &DispatchResult) {
        let open = PlannedOpen {
            item: file.clone(),
            resume_from: None,
            effect: Effect::List(vec![file], 0, Vec::new(), scan::Titles::new()),
            subtitles: Vec::new(),
            automatic: false,
        };
        self.opened_with(open, result);
    }

    /// Something other than the playlist opened `item` (History, a link, a
    /// single dropped file): it replaces the playlist. A local media file plays
    /// alone while its folder is listed; anything else plays alone.
    pub fn followed_open(&mut self, item: PlaylistItem, outcome: OpenOutcome) {
        let effect = match &item {
            PlaylistItem::Local(path) if media_formats::is_media(path) => {
                Effect::Folder { queued: Vec::new() }
            }
            _ => Effect::List(vec![item.clone()], 0, Vec::new(), scan::Titles::new()),
        };
        self.opened(
            PlannedOpen {
                item,
                resume_from: None,
                effect,
                subtitles: Vec::new(),
                automatic: false,
            },
            outcome,
        );
    }

    /// The claimed queue already includes folder expansion and all edits.
    /// Listing the folder again would replace them and lose duplicate rows.
    pub(crate) fn restored(
        &mut self,
        queue: okp_core::queue_resume::ResumeQueue,
        jellyfin_streams: Vec<String>,
        history: &crate::history::SessionHistory,
    ) {
        self.closed();
        self.forget_added();
        let films = queue.play_next_rows().into_iter().filter_map(|row| {
            let film = queue.entries.get(row)?.jellyfin_ref()?;
            Some((row, film.clone()))
        });
        let films: Vec<_> = films.collect();
        if queue.restore_rows(&mut self.list, jellyfin_streams) {
            for (row, film) in films {
                self.waited(row, film);
            }
        }
        // The handoff only carries public IDs. Build the profile's title
        // index once, and only for a queue containing videos.
        let mut titles = std::cell::LazyCell::new(|| history.visible_youtube_titles());
        for item in self.list.items() {
            if let PlaylistItem::Url(url) = item
                && let Some(title) = titles.remove(url)
                && okp_core::playlist_library::valid_label(&title)
            {
                self.url_titles.insert(url.clone(), title);
            }
        }
    }

    /// A restored row that was unavailable is authorized now.
    pub fn authorized_row(&mut self, row: &PlaylistItem, stream: PlaylistItem) {
        if let (PlaylistItem::Url(before), PlaylistItem::Url(now)) = (row, &stream)
            && let Some(mark) = self.added.remove(before)
        {
            okp_core::jellyfin::add_row(now);
            self.added.insert(now.clone(), mark);
        }
        if self.list.replace_item(row, stream) {
            self.touch();
        }
    }

    /// Whether the viewer added it with Play Next, played or not.
    pub(crate) fn is_added(&self, item: &PlaylistItem) -> bool {
        item.url().is_some_and(|url| self.added.contains_key(url))
    }

    pub(crate) fn waits(&self, item: &PlaylistItem) -> bool {
        matches!(item, PlaylistItem::Url(url) if self.added.get(url).is_some_and(|it| it.waits))
    }

    fn film_of(&self, item: &PlaylistItem) -> Option<String> {
        let PlaylistItem::Url(url) = item else {
            return None;
        };
        let known = self.added.get(url).cloned().or_else(|| Added::at(url));
        known.map(|it| it.film)
    }

    /// The films of the Jellyfin library that the viewer added with Play Next and that have not
    /// played, in their order. Nobody has seen them end when another film is opened: they follow it.
    /// One that was passed over comes after the others: it could not play, or the viewer went past it.
    fn play_next_films(&mut self) -> Vec<PlaylistItem> {
        let films = self.films_left();
        self.waiting.clear();
        films
    }

    /// They as they are, each film once. The ones between two queues are older than what was added
    /// behind the film that plays.
    fn films_left(&self) -> Vec<PlaylistItem> {
        let ahead = self.list.current().into_iter().chain(self.list.upcoming());
        let ahead: Vec<_> = ahead.filter(|row| self.waits(row)).collect();
        let rows = self.list.items().iter();
        let passed = rows.filter(|row| self.waits(row) && !ahead.contains(row));
        let mut films = Vec::new();
        let mut named = HashSet::new();
        for row in ahead.iter().copied().chain(&self.waiting).chain(passed) {
            if row_lives(row) && self.film_of(row).is_none_or(|film| named.insert(film)) {
                films.push(row.clone());
            }
        }
        films
    }

    /// What the next start may be told of them. A film of a private session has nothing to say there.
    pub(crate) fn films_to_keep(&self) -> Vec<(PlaylistItem, Added)> {
        let films = self.films_left().into_iter();
        let marked = films.filter_map(|row| {
            let mark = self.added.get(row.url()?)?.clone();
            mark.saved.is_some().then_some((row, mark))
        });
        marked.collect()
    }

    /// Nothing else is left to save at a quit but these films: a queue of them that waits for Play.
    pub(crate) fn keep_films(&self) -> Option<KeptQueue> {
        let mut queue = KeptQueue::empty();
        queue.add_first(self.films_to_keep());
        queue.list.current().is_some().then_some(queue)
    }

    /// The films of Play Next in `queue`, which was put aside for a private session. They follow what
    /// is opened next, behind the ones that were added since.
    pub(crate) fn join_aside(&mut self, queue: &KeptQueue) {
        let mut named: HashSet<_> = self
            .films_left()
            .iter()
            .filter_map(|it| self.film_of(it))
            .collect();
        for (row, mark) in queue.films() {
            if named.insert(mark.film.clone())
                && let Some(url) = row.url()
            {
                self.added.insert(url.to_owned(), mark);
                self.waiting.push(row);
            }
        }
    }

    /// The new queue is there already, and the films of Play Next follow what is in front of it.
    pub(crate) fn films_follow_front(&mut self) {
        let Some(front) = self.list.current().cloned() else {
            return;
        };
        let mut films = self.play_next_films();
        films.retain(|row| *row != front);
        self.list
            .remove_unavailable_matching(|row| films.contains(row));
        self.waiting = films;
        self.follow_with_waiting();
    }

    /// Whether a film of Play Next in the queue waits for its account.
    pub(crate) fn awaits_account(&self) -> bool {
        let mut rows = self.list.items().iter().filter(|row| self.waits(row));
        rows.any(|row| {
            row.url()
                .is_some_and(okp_core::jellyfin::is_resume_placeholder)
        })
    }

    /// Nothing is open any more, and films of Play Next wait. Up Next shows them, the first one ready
    /// for Play.
    pub(crate) fn show_waiting(&mut self) {
        let films = std::mem::take(&mut self.waiting);
        if let Some(first) = films.first().cloned() {
            self.show_in_order(films, &first);
        }
    }

    /// The film of Play Next whose turn is the next one.
    pub(crate) fn next_film(&self) -> Option<PlaylistItem> {
        let ahead = self.list.upcoming().into_iter();
        let mut rows = ahead.chain(self.list.items());
        rows.find(|row| self.waits(row)).cloned()
    }

    /// The row in front has left without another in its place: this one stands there now.
    pub(crate) fn stand_at(&mut self, row: &PlaylistItem) {
        let index = self.list.items().iter().position(|it| it == row);
        if index.is_some_and(|index| self.list.point_at(index)) {
            self.touch();
        }
    }

    /// `items` play in this order, also with Shuffle.
    fn show_in_order(&mut self, items: Vec<PlaylistItem>, front: &PlaylistItem) {
        self.list.reset(items, front);
        if self.list.shuffle() {
            self.list.restore_shuffle((0..self.list.len()).collect());
        }
        self.touch();
    }

    /// Whether a film in front waits for Play, or nothing does.
    pub(crate) fn takes_films_first(&self) -> bool {
        self.list.current().is_none_or(|row| self.waits(row))
    }

    /// Play Next for films of the library while nothing is open: they wait in front of the others.
    /// False when `sources` are anything else.
    pub(crate) fn wait_first(&mut self, sources: &[MediaSource]) -> bool {
        let films: Vec<_> = sources.iter().map(MediaSource::to_item).collect();
        if films.is_empty() || !films.iter().all(|item| added_film(item).is_some()) {
            return false;
        }
        films.iter().for_each(|film| self.note_added(film));
        self.remove_again(&films, None);
        let ahead: Vec<_> = self
            .list
            .current()
            .into_iter()
            .chain(self.list.upcoming())
            .collect();
        let behind = self.list.items().iter().filter(|row| !ahead.contains(row));
        let rows = behind
            .chain(&films)
            .chain(ahead.iter().copied())
            .cloned()
            .collect();
        self.show_in_order(rows, &films[0]);
        true
    }

    fn note_added(&mut self, item: &PlaylistItem) {
        if let PlaylistItem::Url(url) = item
            && !self.added.contains_key(url)
            && let Some(added) = Added::at(url)
        {
            self.added.insert(url.clone(), added);
        }
    }

    /// A film that waits already moves: each Play Next gives it another address.
    fn remove_again(&mut self, films: &[PlaylistItem], current: Option<&PlaylistItem>) {
        let named: Vec<_> = films.iter().filter_map(added_film).collect();
        let goes: HashSet<_> = self
            .list
            .items()
            .iter()
            .filter(|row| !films.contains(row) && Some(*row) != current && self.waits(row))
            .filter(|row| self.film_of(row).is_some_and(|film| named.contains(&film)))
            .cloned()
            .collect();
        if !goes.is_empty() {
            remove_rows(&mut self.list, |row| goes.contains(row));
        }
    }

    /// The row at `index` is a film of Play Next that had not played when the last start ended.
    fn waited(&mut self, index: usize, film: JellyfinRef) {
        let Some(row) = self.list.items().get(index).cloned() else {
            return;
        };
        let Some(url) = row.url() else { return };
        okp_core::jellyfin::add_row(url);
        let mark = Added {
            film: film.item.simple().to_string(),
            saved: Some(film),
            tracks: None,
            waits: true,
        };
        self.added.insert(url.to_owned(), mark);
        if !row_lives(&row) {
            wait_for_account(&mut self.list, &mut self.added, &row);
        }
    }

    /// The queue of the last start waited for Play with a film in front: the films of it are Play Next.
    pub(crate) fn films_waited(&mut self) {
        if self
            .list
            .current()
            .is_some_and(|row| self.film_of(row).is_some())
        {
            for row in self.list.items().to_vec() {
                self.note_added(&row);
            }
        }
    }

    /// `item` plays. From now on it is a row like any other.
    pub(crate) fn played(&mut self, item: &PlaylistItem) {
        if let PlaylistItem::Url(url) = item
            && let Some(added) = self.added.get_mut(url)
        {
            added.waits = false;
        }
    }

    /// Which films wait here now.
    pub(crate) fn films_named(&self) -> HashSet<String> {
        let films = self.films_left();
        films.iter().filter_map(|row| self.film_of(row)).collect()
    }

    /// The private session is over, and `open` may play on. The films that wait here were added in it: the
    /// ones from before were put aside. The library may not have heard of that session yet, so nothing
    /// in a row tells. One that is open may still come to play, but it does not wait any more.
    pub(crate) fn private_films_leave(&mut self, open: Option<&PlaylistItem>) {
        let rows = self.list.items().iter().chain(&self.waiting);
        let goes = rows.filter(|row| self.waits(row) && Some(*row) != open);
        let goes: Vec<_> = goes.cloned().collect();
        self.waiting.clear();
        if let Some(open) = open {
            self.played(open);
        }
        if self
            .list
            .remove_unavailable_matching(|row| goes.contains(row))
            > 0
        {
            self.touch();
        }
    }

    /// A private session begins, and these rows stay in sight. Those without their account follow nothing
    /// that is opened in it. The others lose their marks when it puts the queue back.
    pub(crate) fn films_stay_behind(&mut self) {
        self.added
            .retain(|url, _| !okp_core::jellyfin::is_resume_placeholder(url));
    }

    /// None of them is played any more.
    pub fn forget_waiting(&mut self) {
        self.closed();
        self.forget_added();
    }

    fn forget_added(&mut self) {
        self.waiting.clear();
        for (url, _) in self.added.drain() {
            okp_core::jellyfin::release_added_row(&url);
        }
    }

    pub(crate) fn added(&self) -> &AddedRows {
        &self.added
    }

    /// The rules have changed. No film of Play Next has a title or opens before the library has looked at
    /// it under the new ones.
    pub(crate) fn hold_added(&mut self) {
        okp_core::jellyfin::hold_added_rows(self.added.keys().map(String::as_str));
        self.touch();
    }

    /// The library lets go of the rows that have left the queue.
    fn release_added(&mut self) {
        if self.added.is_empty() {
            return;
        }
        let owed = self.active.iter().flat_map(|active| match &active.kind {
            JobKind::Resolve { queued, .. } => queued.as_slice(),
            JobKind::Folder { .. } => &[],
        });
        let rows = self.list.items().iter().chain(&self.waiting).chain(owed);
        let here: HashSet<_> = rows.filter_map(PlaylistItem::url).collect();
        self.added.retain(|url, _| {
            let stays = here.contains(url.as_str());
            if !stays {
                okp_core::jellyfin::release_added_row(url);
            }
            stays
        });
    }

    /// The library has changed what its rows are. One whose account has gone waits for it, as after a
    /// launch. One of a private session goes. `open` plays on.
    pub(crate) fn library_changed(&mut self, open: Option<&PlaylistItem>) {
        if self.added.is_empty() {
            return;
        }
        let dead: Vec<_> = self
            .added
            .keys()
            .map(|url| PlaylistItem::Url(url.clone()))
            .collect();
        for row in dead
            .iter()
            .filter(|row| !row_lives(row) && Some(*row) != open)
        {
            wait_for_account(&mut self.list, &mut self.added, row);
        }
        let gone = |row: &PlaylistItem| dead.contains(row) && !row_lives(row) && Some(row) != open;
        if open.is_none() {
            remove_rows(&mut self.list, gone); // the next one stands in front
        } else {
            self.list.remove_unavailable_matching(gone);
        }
        self.touch();
    }

    /// Take out these rows of the library, none of which plays. `all`: Play Next is forgotten.
    pub(crate) fn library_leaves(
        &mut self,
        all: bool,
        goes: impl Fn(&PlaylistItem) -> bool,
    ) -> bool {
        if all {
            self.forget_added();
        }
        let changed = remove_rows(&mut self.list, goes);
        if changed {
            self.leave_folder();
            self.prune_titles();
            if self.list.is_empty() {
                self.closed();
            }
        }
        self.changed(changed)
    }

    /// Put them behind the film that has taken the place of the queue. One that is in the new queue
    /// already, as it is itself or in a saved copy, does not come twice.
    fn follow_with_waiting(&mut self) {
        if self.list.current().is_none() {
            return;
        }
        let rows = self.list.items().iter();
        let here: Vec<_> = rows.filter_map(|row| self.film_of(row)).collect();
        let mut films = std::mem::take(&mut self.waiting);
        films.retain(|item| self.film_of(item).is_some_and(|film| !here.contains(&film)));
        if films.is_empty() {
            return;
        }
        let (file, url) = match self.list.current() {
            Some(PlaylistItem::Local(path)) => (Some(path.clone()), None),
            Some(PlaylistItem::Url(url)) => (None, Some(url.clone())),
            None => return,
        };
        self.list.queue_insert(
            file.as_deref(),
            url.as_deref(),
            films,
            okp_core::playlist::QueueInsertMode::PlayNext,
        );
        self.touch();
    }

    /// The media was closed: the playlist empties and any read stops. A film that waits after it is
    /// kept for the next one.
    pub fn closed(&mut self) {
        self.waiting = self.play_next_films();
        self.guest = false;
        self.private = false;
        self.opened_private = false;
        self.guest_open = false;
        self.stop_reading();
        self.list.clear();
        self.folder_owed = None;
        self.original_url = None;
        self.url_titles.clear();
        self.touch();
    }

    /// The media was retired without closing the playlist (its file went to
    /// Trash): any read stops and nothing advances, but the items stay.
    pub fn stop_reading(&mut self) {
        if self.active.is_some() {
            self.touch();
        }
        self.supersede();
        self.advance_due = false;
    }

    /// An open that is still being read is not wanted any more. What was in front stays, and when
    /// it has ended meanwhile, the next item follows.
    pub fn stop_opening(&mut self) {
        if self.is_opening() {
            self.leave_opening();
            self.touch();
        }
    }

    /// Drop the open that is being read. The listing it was put before goes on.
    fn leave_opening(&mut self) {
        if self.is_opening() {
            let listing = self.listing.take();
            self.supersede();
            self.active = listing;
        }
    }

    /// Record how the session's open of `open` went.
    pub(crate) fn opened_with(&mut self, open: PlannedOpen, result: &DispatchResult) {
        if let Some(outcome) = Self::outcome_of(result) {
            self.opened(open, outcome);
        }
    }

    fn outcome_of(result: &DispatchResult) -> Option<OpenOutcome> {
        match result {
            DispatchResult::Accepted { .. } => Some(OpenOutcome::Opened),
            DispatchResult::Failed { .. } => Some(OpenOutcome::Failed),
            // An open is answered with none of the others.
            DispatchResult::NoOp {}
            | DispatchResult::Rejected { .. }
            | DispatchResult::Applied {}
            | DispatchResult::Perform {}
            | DispatchResult::History { .. }
            | DispatchResult::Chapters { .. }
            | DispatchResult::SeekDetails { .. }
            | DispatchResult::Screenshot { .. }
            | DispatchResult::Subtitles { .. }
            | DispatchResult::ClipExport { .. }
            | DispatchResult::SaveVideo { .. } => None,
        }
    }

    /// Record how the open of `open` went. An open the core state machine
    /// accepted owns the playlist whether or not the engine took it; only an
    /// opened local file has its folder listed. Whatever ended before is
    /// followed by this open, not by the auto-advance.
    pub fn opened(&mut self, open: PlannedOpen, outcome: OpenOutcome) {
        let accepted = match outcome {
            OpenOutcome::Opened => true,
            OpenOutcome::Failed => false,
            OpenOutcome::Refused => return,
        };
        self.advance_due = false;
        self.automatic_open = accepted && open.automatic;
        if open.opens_new_queue() {
            self.waiting = self.play_next_films();
        }
        let replaces = open.opens_new_queue();
        match open.effect {
            Effect::Cursor(index) | Effect::ForwardStep(index) => {
                // An item picked from the playlist an open is still being read
                // to replace: the pick is newer, so the read is dropped. Nobody picked what
                // follows by itself.
                if !open.automatic
                    && self
                        .active
                        .as_ref()
                        .is_some_and(|active| matches!(active.kind, JobKind::Resolve { .. }))
                {
                    self.leave_opening();
                }
                if open.automatic || matches!(open.effect, Effect::ForwardStep(_)) {
                    self.list.commit_auto_advance(index);
                } else {
                    self.list.set_current_index(index);
                }
            }
            Effect::Folder { queued } => {
                self.leave_opening();
                self.folder_owed = Some(open.item.clone());
                self.original_url = None;
                self.url_titles.clear();
                let file = match &open.item {
                    PlaylistItem::Local(path) if accepted => Some(path.clone()),
                    _ => None,
                };
                // A listing in flight for the same folder is kept and retargeted
                // at this file: a thread stuck in a read of a hung mount cannot be
                // stopped, so opening one file after another there must not pile
                // up a stuck thread per open.
                let retargeted = match (&mut self.active, &file) {
                    (
                        Some(ActiveJob {
                            kind: JobKind::Folder { file: listing },
                            ..
                        }),
                        Some(file),
                    ) if listing.parent().is_some() && listing.parent() == file.parent() => {
                        *listing = file.clone();
                        true
                    }
                    _ => false,
                };
                if !retargeted {
                    self.supersede();
                }
                let mut items = vec![open.item.clone()];
                for item in queued {
                    if !items.contains(&item) {
                        items.push(item);
                    }
                }
                self.list.reset(items, &open.item);
                if !retargeted && let Some(file) = file {
                    self.start(Job::Folder(file));
                }
            }
            Effect::List(mut items, index, labels, titles) => {
                self.folder_owed = None;
                self.url_titles = titles;
                self.supersede();
                for item in &mut items {
                    canonicalize_playlist_page(item);
                }
                self.original_url = match items.as_slice() {
                    [PlaylistItem::Url(url)] => {
                        PlaylistPage::parse(url).map(PlaylistPage::into_url)
                    }
                    _ => None,
                };
                let current = items[index].clone();
                self.list.reset(items, &current);
                self.list.set_labels(labels);
                self.list.set_current_index(index);
                self.prune_titles();
            }
        }
        if replaces {
            self.follow_with_waiting();
        }
        self.touch();
    }

    /// Whether a failed load of `ended` is an automatic step onto a saved
    /// Jellyfin row that the server withdrew after Play. Skip it like a row
    /// that was missing from the start. A failed explicit Retry still reports.
    pub fn skips_failed_load(&self, ended: &PlaylistItem) -> bool {
        self.automatic_open
            && self.list.current() == Some(ended)
            && unavailable_reason(ended).is_some()
            && !matches!(ended, PlaylistItem::Url(url) if okp_core::jellyfin::saved_account_closed(url))
    }

    /// The current item reached its end of file. [`Self::poll`] decides what
    /// plays next.
    pub fn end_of_file(&mut self) {
        self.advance_due = true;
    }

    /// Fold in finished jobs and decide what plays after an end of file.
    /// `ended` is the media the caller is at the end of, if it is.
    pub fn poll(&mut self, ended: Option<&PlaylistItem>) -> Vec<Background> {
        self.poll_with(ended, None)
    }

    /// A tentative open must not cancel a read in the visible queue until it succeeds.
    /// Keep additions in the order they still have there, including any moves or removals.
    pub fn poll_replacement(&mut self, visible: &Playlist) -> Vec<Background> {
        self.poll_with(None, Some(visible))
    }

    fn poll_with(
        &mut self,
        ended: Option<&PlaylistItem>,
        visible: Option<&Playlist>,
    ) -> Vec<Background> {
        // Rearm the disk wakeup before taking its results out of the inbox. A worker that
        // finished while the previous wakeup was pending has already put its result there.
        self.checks.take();
        let finished = std::mem::take(&mut *self.inbox.lock().unwrap_or_else(|p| p.into_inner()));
        let mut steps = Vec::new();
        for Finished { job, outcome } in finished {
            // A job superseded by a newer open is no longer the active one.
            let active = if let Some(active) = self.active.take_if(|active| active.id == job) {
                self.active = self.listing.take();
                active
            } else if let Some(listing) = self.listing.take_if(|listing| listing.id == job) {
                listing
            } else {
                continue;
            };
            self.touch();
            match (outcome.without(&active.gone), active.kind) {
                // The listing is for the file it was last retargeted at.
                (
                    Outcome::Folder {
                        siblings: Some(siblings),
                        ..
                    },
                    JobKind::Folder { file },
                ) => {
                    // The folder that a drive was mounted at is empty while the drive is away, and
                    // a reading that broke off is short: that was not the one of the file.
                    if siblings.contains(&file) {
                        self.folder_owed = None;
                    }
                    self.merge_folder(&file, siblings, &active.gone);
                }
                (Outcome::Folder { .. }, _) => {}
                (Outcome::Resolved(resolution), kind) => {
                    let queued = match kind {
                        JobKind::Resolve { queued, .. } => queued,
                        JobKind::Folder { .. } => Vec::new(),
                    };
                    let step = self.resolved(
                        visible.unwrap_or(&self.list),
                        resolution,
                        &queued,
                        active.subtitles,
                    );
                    if matches!(step, Background::NothingPlayable { .. }) {
                        self.guest_open = false; // it was about this read
                    }
                    steps.push(step);
                }
            }
        }
        // An end of file waits for a read in flight: the rest of the folder,
        // or the open being read, decides what plays next. Not for a disk that may never say
        // whether a remembered file is there, unless there is nothing else to play.
        let waits = match &self.active {
            Some(active) if active.check.is_some() => {
                self.listing.is_some() || self.next_available_index().is_none()
            }
            active => active.is_some(),
        };
        if !self.advance_due || waits {
            return steps;
        }
        self.advance_due = false;
        // A newer open of the user's wins over advancing the old playlist, and
        // nothing advances once the session has left the item that ended.
        if steps.iter().any(|step| matches!(step, Background::Open(_)))
            || !ended.is_some_and(|ended| match (self.list.current(), ended) {
                (Some(PlaylistItem::Url(queued)), PlaylistItem::Url(playing)) => {
                    queued == playing || okp_core::url_start::url_identity(queued) == *playing
                }
                (current, _) => current == Some(ended),
            })
        {
            return steps;
        }
        match self
            .next_available_index()
            .and_then(|index| Some((index, self.list.get(index)?)))
        {
            Some((index, item)) => {
                let replay_from_start = self.list.repeat() == CoreRepeatMode::One
                    && Some(index) == self.list.current_index();
                steps.push(Background::Open(PlannedOpen {
                    subtitles: Vec::new(),
                    automatic: true,
                    item: item.clone(),
                    resume_from: replay_from_start.then_some(0.0),
                    effect: Effect::Cursor(index),
                }));
            }
            None => steps.push(Background::NothingNext),
        }
        steps
    }

    /// What a finished open's read plays: its items, then whatever of
    /// `queued` is still in the playlist, in playlist order.
    fn resolved(
        &self,
        visible: &Playlist,
        resolution: scan::Resolution,
        queued: &[PlaylistItem],
        subtitles: Vec<PathBuf>,
    ) -> Background {
        let queued = visible
            .items()
            .iter()
            // Films of Play Next go right behind what opens, each in its turn.
            .filter(|item| queued.contains(item) && !self.waits(item))
            .cloned();
        match resolution {
            scan::Resolution::Folder(path) => Background::Open(PlannedOpen {
                subtitles,
                automatic: false,
                item: PlaylistItem::Local(path),
                resume_from: None,
                effect: Effect::Folder {
                    queued: queued.collect(),
                },
            }),
            scan::Resolution::List(items) => {
                Self::resolved_list(items, scan::Titles::new(), queued, subtitles)
            }
            scan::Resolution::Saved(items, titles) => {
                Self::resolved_list(items, titles, queued, subtitles)
            }
            scan::Resolution::Nothing => Background::NothingPlayable { subtitles },
        }
    }

    fn resolved_list(
        mut items: Vec<PlaylistItem>,
        titles: scan::Titles,
        queued: impl Iterator<Item = PlaylistItem>,
        subtitles: Vec<PathBuf>,
    ) -> Background {
        for item in queued {
            if !items.contains(&item) {
                items.push(item);
            }
        }
        Background::Open(PlannedOpen {
            subtitles,
            automatic: false,
            item: items[0].clone(),
            resume_from: None,
            effect: Effect::List(items, 0, Vec::new(), titles),
        })
    }

    /// How many rows longer these make the queue. One that is there already moves.
    pub(crate) fn new_rows(&self, sources: &[MediaSource]) -> usize {
        let rows = self.list.items();
        let here: HashSet<_> = rows.iter().collect();
        let waiting = rows.iter().filter(|row| self.waits(row));
        let films: HashSet<_> = waiting.filter_map(|row| self.film_of(row)).collect();
        let new = sources.iter().map(MediaSource::to_item).filter(|item| {
            !here.contains(item) && !added_film(item).is_some_and(|film| films.contains(&film))
        });
        new.count()
    }

    /// Add `items` around `current`, the media open now. Only media files,
    /// plain `http`/`https` URLs and the films that the Jellyfin client in this process has
    /// given a row for Play Next are queued, each once; the current item and,
    /// when appending, items already queued are skipped.
    pub fn queue(
        &mut self,
        items: Vec<PlaylistItem>,
        mode: QueueInsertMode,
        current: Option<&PlaylistItem>,
    ) -> QueueOutcome {
        let mut additions = Vec::new();
        for mut item in items {
            canonicalize_playlist_page(&mut item);
            let queueable = item.is_queueable() || added_film(&item).is_some();
            if queueable && !additions.contains(&item) {
                additions.push(item);
            }
        }
        if additions.is_empty() {
            return QueueOutcome::NothingQueueable;
        }
        let Some(current) = current else {
            return QueueOutcome::NothingLoaded;
        };
        let (current_file, current_url) = match current {
            PlaylistItem::Local(path) => (Some(path.as_path()), None),
            PlaylistItem::Url(url) => (None, Some(url.as_str())),
        };
        let films: Vec<_> = additions
            .iter()
            .filter(|it| added_film(it).is_some())
            .cloned()
            .collect();
        films.iter().for_each(|film| self.note_added(film));
        self.remove_again(&films, Some(current));
        let inserted = self
            .list
            .queue_insert(current_file, current_url, additions.clone(), mode);
        if inserted.is_some() {
            self.queued_during_open(additions, current);
        }
        match inserted {
            Some(count) => {
                self.touch();
                QueueOutcome::Queued(count)
            }
            None => QueueOutcome::AlreadyQueued,
        }
    }

    /// Carry additions accepted by the visible queue into a pending replacement.
    pub fn queued_during_open(&mut self, additions: Vec<PlaylistItem>, current: &PlaylistItem) {
        if let Some(ActiveJob {
            kind: JobKind::Resolve { queued, .. },
            ..
        }) = &mut self.active
        {
            for item in additions {
                if item != *current && !queued.contains(&item) {
                    queued.push(item);
                }
            }
        }
    }

    /// Append in-process Jellyfin direct-play streams (`okpjellyfin://`) around `current`.
    /// External callers keep using [`Self::queue`], which restricts URLs to public `http(s)`.
    pub fn queue_direct_play_items(
        &mut self,
        items: Vec<PlaylistItem>,
        current: Option<&PlaylistItem>,
    ) -> QueueOutcome {
        let mut additions = Vec::new();
        for item in items {
            let allowed = matches!(
                &item,
                PlaylistItem::Url(url) if okp_core::jellyfin::is_direct_play(url)
            );
            if allowed && !additions.contains(&item) {
                additions.push(item);
            }
        }
        if additions.is_empty() {
            return QueueOutcome::NothingQueueable;
        }
        let Some(current) = current else {
            return QueueOutcome::NothingLoaded;
        };
        let (current_file, current_url) = match current {
            PlaylistItem::Local(path) => (Some(path.as_path()), None),
            PlaylistItem::Url(url) => (None, Some(url.as_str())),
        };
        let inserted = self.list.queue_insert(
            current_file,
            current_url,
            additions,
            QueueInsertMode::Append,
        );
        match inserted {
            Some(count) => {
                self.touch();
                QueueOutcome::Queued(count)
            }
            None => QueueOutcome::AlreadyQueued,
        }
    }

    /// Fill in a finished folder listing: the folder's media in natural order,
    /// then anything queued while it was being listed.
    fn merge_folder(&mut self, file: &Path, siblings: Vec<PathBuf>, gone: &[PlaylistItem]) {
        let mut items = scan::folder_playlist(file, siblings);
        // The file whose folder it is may have left too.
        items.retain(|item| !gone.contains(item));
        for item in self.list.items() {
            if !items.contains(item) {
                items.push(item.clone());
            }
        }
        let current = self
            .list
            .current()
            .cloned()
            .unwrap_or_else(|| PlaylistItem::Local(file.to_path_buf()));
        let mut waiting = self.play_next_films();
        waiting.retain(|item| *item != current); // it is being opened, and stays in front
        items.retain(|item| !waiting.contains(item));
        self.list.reset(items, &current);
        // They follow the film at once, before the rest of its folder.
        self.waiting = waiting;
        self.follow_with_waiting();
    }

    fn changed(&mut self, changed: bool) -> bool {
        if changed {
            self.touch();
        }
        changed
    }

    fn touch(&mut self) {
        self.initial_candidates = None;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Start `job` as the one in flight. Returns false if no thread could be
    /// started.
    fn start(&mut self, job: Job) -> bool {
        self.next_job += 1;
        let kind = match &job {
            Job::Folder(file) => JobKind::Folder { file: file.clone() },
            Job::Resolve(sources) => JobKind::Resolve {
                sources: sources.clone(),
                queued: Vec::new(),
            },
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let started = if let Job::Resolve(sources) = &job
            && let [row @ PlaylistItem::Local(path)] = sources.as_slice()
            && scan::is_playlist_file(path)
        {
            let about = scan::Check::Playlist(
                Arc::clone(&self.fs),
                self.next_job,
                row.clone(),
                Arc::clone(&cancel),
            );
            self.checks.retain(|_| false);
            self.checks
                .ask([(self.next_job.to_string(), Some(path.clone()), about)]);
            true
        } else {
            scan::spawn(
                Arc::clone(&self.fs),
                job,
                self.next_job,
                Arc::clone(&cancel),
                Arc::clone(&self.inbox),
                Arc::clone(&self.notify),
            )
        };
        if started {
            self.active = Some(ActiveJob {
                id: self.next_job,
                cancel,
                subtitles: Vec::new(),
                kind,
                gone: Vec::new(),
                check: None,
            });
        }
        started
    }

    /// Stop the job in flight; whatever it reports is ignored.
    fn supersede(&mut self) {
        self.guest_open = false;
        for active in self.active.take().into_iter().chain(self.listing.take()) {
            active.cancel.store(true, Ordering::Release);
        }
    }
}

/// Match the page identity used by the session while metadata is pending,
/// including when more items are queued before the first video opens.
fn canonicalize_playlist_page(item: &mut PlaylistItem) {
    if let PlaylistItem::Url(url) = item
        && let Some(page) = PlaylistPage::parse(url)
    {
        *url = page.into_url();
    }
}

fn unavailable_reason(item: &PlaylistItem) -> Option<&'static str> {
    match item {
        PlaylistItem::Url(url) if okp_core::jellyfin::is_resume_placeholder(url) => {
            Some("Jellyfin title: needs its sign-in and server")
        }
        PlaylistItem::Url(url) if okp_core::jellyfin::is_unavailable_playlist_stream(url) => {
            Some(okp_core::jellyfin::unavailable_reason(url))
        }
        _ => None,
    }
}

/// A row that cannot play keeps the title it was shown with (#1793). Without one, `reason` names it.
fn title_or(reason: &str, item: &PlaylistItem) -> String {
    let title = match item {
        PlaylistItem::Url(url) => okp_core::jellyfin::unavailable_title(url),
        PlaylistItem::Local(_) => None,
    };
    title.unwrap_or_else(|| reason.to_owned())
}

/// An edited or stale snapshot must fail as a whole. Filtering its entries
/// would play a different occurrence at the selected index.
fn is_saved_item(item: &PlaylistItem) -> bool {
    use okp_core::playlist_library::PlaylistSource;
    match item {
        PlaylistItem::Local(path) => PlaylistSource::Local { path: path.clone() }.valid(),
        PlaylistItem::Url(url) => {
            okp_core::jellyfin::is_saved_playlist_stream(url)
                || PlaylistSource::YouTube { url: url.clone() }.valid()
        }
    }
}

/// Whether `item` can play: a media file, or a URL the engine can open.
fn is_playable(item: &PlaylistItem) -> bool {
    match item {
        PlaylistItem::Local(path) => media_formats::is_media(path),
        PlaylistItem::Url(url) => media_formats::is_playable_url(Some(url)),
    }
}

/// Entropy for shuffle when a shell gives no seed.
fn clock_seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15)
}

#[cfg(test)]
pub(crate) mod tests;
